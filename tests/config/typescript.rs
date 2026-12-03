mod outputs;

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
        let mut command = self.sample.cmd();
        command.args(["run", "--raw", "--"]).arg(&self.compiler);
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
    assert!(project.compile(&args).contains("settings/state/check.data"));

    fs::write(root.join("unrelated.ts"), "export const other = 2").unwrap();
    assert!(!project.compile(&args).contains("TSFILE:"));

    fs::write(root.join("pkg/item.ts"), "export const item = 2").unwrap();
    assert!(project.compile(&args).contains("settings/state/check.data"));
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
    assert!(project.compile(&[]).contains("TSFILE:"));

    git(
        &project.sample.repo,
        &["worktree", "lock", project.checkout().to_str().unwrap()],
    );

    assert!(!project.compile(&[]).contains("TSFILE:"));
    assert!(
        project
            .sample
            .warm(&["explain"])
            .contains("state/build.data")
    );

    project.sample.warm(&["pool", "prune", "--keep", "0"]);
    fs::write(
        project.sample.repo.join("main.ts"),
        "export const value: number = 'wrong';",
    )
    .unwrap();

    let result: Output = project.command().output().unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("TS2322"));
}

#[test]
fn inspection_stops_a_descendant_that_holds_compiler_stdout_open() {
    use std::os::unix::fs::PermissionsExt;

    let sample = Sample::new(&[("tsconfig.json", "{}")]);
    let package = sample.root.path().join("typescript");
    let compiler = package.join("bin/tsc");
    fs::create_dir_all(compiler.parent().unwrap()).unwrap();
    fs::write(
        package.join("package.json"),
        r#"{"name":"typescript","bin":{"tsc":"bin/tsc"}}"#,
    )
    .unwrap();
    fs::write(
        &compiler,
        r#"#!/bin/sh
if [ "$1" = --showConfig ]; then
    (sleep 12 && touch "$FINISHED") &
    exit 0
fi
echo compiled
"#,
    )
    .unwrap();
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o755)).unwrap();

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

fn options() -> Value {
    json!({
        "types": [],
        "incremental": true,
        "outDir": "dist",
        "tsBuildInfoFile": "state/build.data",
        "listEmittedFiles": true
    })
}
