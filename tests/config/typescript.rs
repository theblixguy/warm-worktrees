mod outputs;
mod reuse;

use super::support::{Sample, git, success};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

struct TypeScriptProject {
    sample: Sample,
    compiler: PathBuf,
}

impl TypeScriptProject {
    fn new(options: &Value) -> Self {
        let compiler = std::env::var_os("WARM_TEST_TSC")
            .map(PathBuf::from)
            .or_else(|| {
                let paths = std::env::var_os("PATH")?;
                std::env::split_paths(&paths)
                    .map(|dir| dir.join("tsc"))
                    .find(|bin| bin.is_file())
            })
            .expect("Install TypeScript 7.0.2 on PATH or set WARM_TEST_TSC")
            .canonicalize()
            .expect("resolve TypeScript compiler");

        let config = json!({ "compilerOptions": options, "include": ["*.ts"] });
        let sample = Sample::new(&[
            ("tsconfig.json", &config.to_string()),
            ("main.ts", "export const value: number = 1;"),
        ]);
        Self { sample, compiler }
    }

    fn command(&self) -> Command {
        self.command_with(&self.compiler)
    }

    fn command_with(&self, compiler: &std::path::Path) -> Command {
        let mut command = self.sample.cmd();
        command.args(["run", "--raw", "--"]).arg(compiler);
        command
    }

    fn command_with_settings(&self, args: &[&str]) -> Command {
        let file = self.settings_file(args, "settings.json");
        let mut command = self.controlled_compiler();
        command.args(args).env("SETTINGS", file);
        command
    }

    fn settings_file(&self, args: &[&str], name: &str) -> PathBuf {
        let settings = success(
            Command::new(&self.compiler)
                .current_dir(&self.sample.repo)
                .args(args)
                .arg("--showConfig")
                .output()
                .unwrap(),
        );
        let file = self.sample.root.path().join(name);
        fs::write(&file, settings).unwrap();
        file
    }

    fn controlled_compiler(&self) -> Command {
        let compiler = compiler_script(
            &self.sample,
            r#"#!/bin/sh
for arg do
    if [ "$arg" = --showConfig ]; then
        case "$INSPECTION" in
            fail) exit 1 ;;
            timeout) exec sleep 12 ;;
        esac
        if [ -n "$SETTINGS" ]; then exec cat "$SETTINGS"; fi
    fi
done
exec "$REAL_TSC" "$@"
"#,
        );
        let mut command = self.command_with(&compiler);
        command
            .env("REAL_TSC", &self.compiler)
            .env_remove("SETTINGS")
            .env_remove("INSPECTION");
        command
    }

    fn compile(&self, args: &[&str]) -> String {
        success(self.command().args(args).output().unwrap())
    }

    fn checkout(&self) -> PathBuf {
        let report: Value =
            serde_json::from_str(&self.sample.warm(&["explain", "--json"])).unwrap();
        PathBuf::from(report["checkout"].as_str().unwrap())
    }
}

#[test]
fn type_check_reuses_the_project_specific_build_info_across_unrelated_edits() {
    let project = TypeScriptProject::new(&options());
    let root = &project.sample.repo;
    fs::create_dir(root.join("settings")).unwrap();
    fs::create_dir(root.join("pkg")).unwrap();
    fs::write(
        root.join("settings/base.json"),
        json!({
            "compilerOptions": {
                "types": [],
                "incremental": true,
                "noEmit": true,
                "tsBuildInfoFile": "state/check.data",
                "listEmittedFiles": true
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        root.join("pkg/check.json"),
        r#"{"extends":"../settings/base.json","files":["item.ts"]}"#,
    )
    .unwrap();
    fs::write(root.join("pkg/item.ts"), "export const item = 1").unwrap();

    let args = ["-p", "pkg/check.json"];
    let mut command = project.command_with_settings(&args);
    let mut compile = || success(command.output().unwrap());
    assert!(compile().contains("settings/state/check.data"));

    fs::write(root.join("unrelated.ts"), "export const other = 2").unwrap();
    assert!(!compile().contains("TSFILE:"));

    fs::write(root.join("pkg/item.ts"), "export const item = 2").unwrap();
    assert!(compile().contains("settings/state/check.data"));
    assert!(!root.join("settings/state/check.data").exists());
}

#[test]
fn npm_wrapped_tsc_leaves_dependency_installation_and_retention_to_project() {
    let mut opts = options();
    opts["noEmit"] = json!(true);

    let project = TypeScriptProject::new(&opts);
    fs::write(
        project.sample.repo.join("package.json"),
        r#"{"scripts":{"build":"tsc"}}"#,
    )
    .unwrap();

    let paths = std::env::var_os("PATH").unwrap();
    let path = std::env::join_paths(
        std::iter::once(project.compiler.parent().unwrap().to_owned())
            .chain(std::env::split_paths(&paths)),
    )
    .unwrap();

    let run = || {
        success(
            project
                .sample
                .cmd()
                .env("PATH", &path)
                .env("npm_config_offline", "true")
                .env(
                    "npm_config_cache",
                    project.sample.root.path().join("npm-cache"),
                )
                .args(["run", "--raw", "--", "npm", "run", "build"])
                .output()
                .unwrap(),
        )
    };
    assert!(run().contains("state/build.data"));

    fs::write(
        project.sample.repo.join("extra.ts"),
        "export const other = 2",
    )
    .unwrap();

    assert!(run().contains("state/build.data"));
    assert!(!project.checkout().join("package-lock.json").exists());
}

#[test]
fn a_fresh_type_check_uses_compatible_build_info_and_reports_new_errors() {
    let mut opts = options();
    opts["noEmit"] = json!(true);

    let project = TypeScriptProject::new(&opts);
    let mut command = project.command_with_settings(&[]);
    assert!(success(command.output().unwrap()).contains("TSFILE:"));

    git(
        &project.sample.repo,
        &["worktree", "lock", project.checkout().to_str().unwrap()],
    );

    assert!(!success(command.output().unwrap()).contains("TSFILE:"));
    let report: Value = serde_json::from_str(&project.sample.warm(&["explain", "--json"])).unwrap();
    assert_eq!(
        report["reuse"]["restoredCaches"],
        json!(["state/build.data"])
    );

    project.sample.warm(&["pool", "prune", "--keep", "0"]);
    fs::write(
        project.sample.repo.join("main.ts"),
        "export const value: number = 'wrong';",
    )
    .unwrap();

    let result: Output = command.output().unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("TS2322"));
}

#[test]
fn a_fresh_type_check_starts_cold_when_inspection_times_out() {
    for (first, second) in [("timeout", "normal"), ("normal", "timeout")] {
        let project = TypeScriptProject::new(&options());
        let mut command = project.command_with_settings(&["--noEmit"]);
        let check = |command: &mut Command, inspection: &str| {
            let output = success(command.env("INSPECTION", inspection).output().unwrap());
            assert!(output.contains("state/build.data"));
            let report: Value =
                serde_json::from_str(&project.sample.warm(&["explain", "--json"])).unwrap();
            let reuse = &report["reuse"];
            assert_eq!(reuse["restoredCaches"], json!([]));
            if inspection == "timeout" {
                assert!(
                    reuse["compilerInspectionError"]
                        .as_str()
                        .unwrap()
                        .contains("timed out")
                );
            } else {
                assert!(reuse["compilerInspectionError"].is_null());
            }
        };
        check(&mut command, first);
        let checkout = project.checkout();
        let repo = &project.sample.repo;
        git(repo, &["worktree", "lock", checkout.to_str().unwrap()]);
        check(&mut command, second);
        assert_ne!(checkout, project.checkout());

        fs::write(
            repo.join("main.ts"),
            "export const value: number = 'wrong';",
        )
        .unwrap();
        let result = command.output().unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stdout).contains("TS2322"));
    }
}

#[test]
fn inspection_stops_a_descendant_that_holds_compiler_stdout_open() {
    let sample = Sample::new(&[("tsconfig.json", "{}")]);
    let compiler = compiler_script(
        &sample,
        r#"#!/bin/sh
if [ "$1" = --showConfig ]; then
    (sleep 12 && touch "$FINISHED") &
    exit 0
fi
echo compiled
"#,
    );

    let finished = sample.root.path().join("finished");
    let result = sample
        .cmd()
        .args(["run", "--raw", "--"])
        .arg(compiler)
        .env("FINISHED", &finished)
        .output()
        .unwrap();

    assert_eq!(success(result), "compiled\n");
    assert!(
        !finished.exists(),
        "inspection waited for an unrelated descendant"
    );
}

fn compiler_script(sample: &Sample, script: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let package = sample.root.path().join("typescript");
    let compiler = package.join("bin/tsc");
    fs::create_dir_all(compiler.parent().unwrap()).unwrap();
    fs::write(
        package.join("package.json"),
        r#"{"name":"typescript","bin":{"tsc":"bin/tsc"}}"#,
    )
    .unwrap();
    fs::write(&compiler, script).unwrap();
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o755)).unwrap();
    compiler
}

fn options() -> Value {
    json!({
        "types": [],
        "incremental": true,
        "outDir": "dist",
        "tsBuildInfoFile": "state/build.data",
        "listEmittedFiles": true
    })
}
