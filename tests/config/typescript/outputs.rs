use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use super::{TypeScriptProject, compiler_script, options};
use crate::support::success;

#[test]
fn preparation_variant_switch_removes_obsolete_generated_javascript() {
    let project = variant_project();
    let mut command = project.command_with_settings(&[]);
    let mut compile = |value| success(command.env("VARIANT", value).output().unwrap());
    assert!(compile("debug").contains("generated/debug.js"));
    assert!(compile("release").contains("generated/release.js"));
    assert!(!project.checkout().join("dist/generated/debug.js").exists());
    assert!(!compile("release").contains("TSFILE:"));
}

#[test]
fn failed_inspection_cannot_leave_javascript_from_an_earlier_variant() {
    let project = variant_project();
    fs::write(project.sample.repo.join(".gitignore"), "dist/\nstate/\n").unwrap();
    let mut command = project.command_with_settings(&[]);
    let checkout = switch_without_build_info(&project, &mut command);
    let generated = checkout.join("dist/generated");
    assert!(checkout.join("dist/main.js").is_file());
    assert!(variant(&mut command, "release", "fail").contains("dist/main.js"));

    variant(&mut command, "preview", "fail");
    assert!(generated.join("preview.js").is_file());
    assert!(!generated.join("release.js").exists());
    assert_eq!(fs::read_to_string(checkout.join("cache")).unwrap(), "keep");

    variant(&mut command, "debug", "normal");
    assert!(generated.join("debug.js").is_file());
    assert!(!generated.join("preview.js").exists());
    assert!(!variant(&mut command, "debug", "normal").contains("TSFILE:"));
}

#[test]
fn an_unverified_compiler_rebuilds_the_overridden_output_after_a_timeout() {
    let project = TypeScriptProject::new(&options());
    let mut command = project.command_with_settings(&["--outDir", "published"]);
    let mut compile = |inspection| success(command.env("INSPECTION", inspection).output().unwrap());
    assert!(compile("timeout").contains("published/main.js"));
    assert!(project.sample.warm(&["explain"]).contains("timed out"));
    assert!(compile("normal").contains("published/main.js"));
    assert!(!compile("normal").contains("TSFILE:"));
    assert!(compile("timeout").contains("published/main.js"));
    assert!(project.checkout().join("published/main.js").is_file());
}

#[test]
fn missing_build_info_does_not_hide_outputs_from_an_inherited_project() {
    let project = inherited_project();
    let mut command = project.controlled_compiler();
    let checkout = switch_without_build_info(&project, &mut command);
    variant(&mut command, "debug", "fail");
    assert!(checkout.join("dist/generated/debug.js").is_file());
    assert!(!checkout.join("dist/generated/release.js").exists());
}

fn switch_without_build_info(project: &TypeScriptProject, command: &mut Command) -> PathBuf {
    variant(command, "debug", "normal");
    let checkout = project.checkout();
    let generated = checkout.join("dist/generated");
    assert!(generated.join("debug.js").is_file());
    fs::write(checkout.join("cache"), "keep").unwrap();
    fs::remove_file(checkout.join("state/build.data")).unwrap();
    variant(command, "release", "fail");
    assert!(generated.join("release.js").is_file());
    assert!(!generated.join("debug.js").exists());
    checkout
}

#[test]
fn switching_project_syntax_on_timeout_clears_the_same_projects_exports() {
    let project = inherited_project();
    let repo = &project.sample.repo;
    let mut command = project.controlled_compiler();
    let config = repo.join("warm.json5");
    let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    settings["outputs"] = json!(["dist"]);
    fs::write(config, settings.to_string()).unwrap();
    variant(&mut command, "debug", "normal");
    let generated = repo.join("dist/generated");
    assert!(generated.join("debug.js").is_file());

    variant(command.args(["-p", "."]), "release", "timeout");
    assert!(project.sample.warm(&["explain"]).contains("timed out"));
    assert!(generated.join("release.js").is_file());
    assert!(!generated.join("debug.js").exists());
    assert_clean_emit(&project, &repo.join("dist"));
}

#[test]
fn shared_bases_respect_the_last_output_override_when_inspection_fails() {
    let project = variant_project();
    let repo = &project.sample.repo;
    fs::rename(repo.join("tsconfig.json"), repo.join("base.json")).unwrap();
    for (file, dir) in [("a.json", "first"), ("b.json", "published")] {
        let base =
            json!({"extends":"./base.json", "compilerOptions":{"outDir":dir, "sourceMap":true}});
        fs::write(repo.join(file), base.to_string()).unwrap();
    }
    fs::write(
        repo.join("tsconfig.json"),
        r#"{"extends":["./a.json","./b.json"]}"#,
    )
    .unwrap();
    fs::write(repo.join(".gitignore"), "state/\npublished/\n").unwrap();
    let mut command = project.controlled_compiler();
    variant(&mut command, "debug", "fail");
    let published = project.checkout().join("published");
    assert!(published.join("generated/debug.js").is_file());
    variant(command.args(["-p", "."]), "release", "fail");
    assert_clean_emit(&project, &published);
}

fn assert_clean_emit(project: &TypeScriptProject, actual: &Path) {
    let checkout = project.checkout();
    run(Command::new(&project.compiler)
        .current_dir(&checkout)
        .args(["--outDir", "clean", "--tsBuildInfoFile", "clean.state"]));
    let diff = Command::new("diff")
        .arg("-r")
        .arg(checkout.join("clean"))
        .arg(actual)
        .output()
        .unwrap();
    assert!(diff.status.success(), "{diff:?}");
}

#[test]
fn failed_inspection_detects_source_maps_disabled_in_a_base_config() {
    for (first, second) in [("fail", "fail"), ("normal", "fail"), ("fail", "normal")] {
        let project = TypeScriptProject::new(&options());
        let repo = &project.sample.repo;
        let config = json!({
            "extends": "./settings/base.json",
            "compilerOptions": options(),
            "files": ["main.ts"]
        });
        fs::write(repo.join("tsconfig.json"), config.to_string()).unwrap();
        fs::write(repo.join("warm.json5"), "{retain: ['settings']}").unwrap();
        project
            .sample
            .warm(&["run", "--", "mkdir", "-p", "settings"]);
        let checkout = project.checkout();
        let base = checkout.join("settings/base.json");
        fs::write(&base, r#"{"compilerOptions":{"sourceMap":true}}"#).unwrap();
        let mut command = project.controlled_compiler();
        run(command.env("INSPECTION", first));
        let map = checkout.join("dist/main.js.map");
        assert!(map.is_file());

        fs::write(base, "{}").unwrap();
        run(command.env("INSPECTION", second));
        assert!(!map.exists(), "{first} then {second}");
        assert_clean_emit(&project, &checkout.join("dist"));
    }
}

#[test]
fn cold_timeouts_resolve_paths_relative_to_the_declaring_config() {
    let project = variant_project();
    let repo = &project.sample.repo;
    fs::create_dir(repo.join("settings")).unwrap();
    fs::rename(repo.join("tsconfig.json"), repo.join("settings/base.json")).unwrap();
    let settings = json!({
        "extends": r".\settings\base.json",
        "compilerOptions": {"rootDir": "."},
        "include": ["*.ts"]
    });
    fs::write(repo.join("tsconfig.json"), settings.to_string()).unwrap();
    fs::write(repo.join(".gitignore"), "dist/\nstate/\n").unwrap();
    let mut command = project.controlled_compiler();
    variant(&mut command, "debug", "timeout");
    let checkout = project.checkout();
    let generated = checkout.join("settings/dist/generated");
    assert!(generated.join("debug.js").is_file());
    assert!(checkout.join("settings/state/build.data").is_file());
    variant(command.args(["-p", "."]), "release", "timeout");
    assert!(generated.join("release.js").is_file());
    assert!(!generated.join("debug.js").exists());
}

#[test]
fn failed_inspection_uses_typescript_path_separators() {
    let mut settings = options();
    settings["outDir"] = json!(r"build\dist");
    settings["tsBuildInfoFile"] = json!(r"state\build.data");
    settings["declaration"] = json!(true);
    let project = variant_project_with(settings);
    let repo = &project.sample.repo;
    fs::write(repo.join(".gitignore"), "build/\nstate/\n").unwrap();
    let mut command = project.controlled_compiler();
    command.args(["--declarationDir", r"build\types"]);
    variant(&mut command, "debug", "fail");
    let checkout = project.checkout();
    assert!(checkout.join("build/dist/generated/debug.js").is_file());
    assert!(checkout.join("build/types/generated/debug.d.ts").is_file());
    variant(&mut command, "release", "fail");
    for (directory, extension) in [("dist", "js"), ("types", "d.ts")] {
        let generated = checkout.join("build").join(directory).join("generated");
        assert!(generated.join(format!("release.{extension}")).is_file());
        assert!(!generated.join(format!("debug.{extension}")).exists());
    }
    assert!(run(&mut command).contains("build/types/generated/release.d.ts"));
}

#[test]
fn changing_output_overrides_keeps_the_other_build() {
    for project in [
        TypeScriptProject::new(&options()),
        project_with_implicit_build_info(),
        unresolved_project(),
    ] {
        assert_separate_builds(&project, ["--outDir", "published"]);
    }
}

#[test]
fn an_unresolved_project_cannot_clear_another_projects_outputs() {
    let project = TypeScriptProject::new(&options());
    let repo = &project.sample.repo;
    let other = json!({
        "extends":"./tsconfig",
        "compilerOptions":{"outDir":"published","tsBuildInfoFile":"published/build.data"}
    });
    fs::write(repo.join("other.json"), other.to_string()).unwrap();
    assert_separate_builds(&project, ["-p", "other.json"]);
}

fn assert_separate_builds(project: &TypeScriptProject, args: [&str; 2]) {
    let repo = &project.sample.repo;
    fs::write(repo.join(".gitignore"), "dist/\npublished/\nstate/\n").unwrap();
    let mut command = project.controlled_compiler();
    run(&mut command);
    let checkout = project.checkout();
    let original = fs::read(checkout.join("dist/main.js")).unwrap();
    run(command.args(args).env("INSPECTION", "timeout"));
    assert_eq!(
        fs::read(checkout.join("published/main.js")).unwrap(),
        original
    );
    assert_eq!(fs::read(checkout.join("dist/main.js")).unwrap(), original);
}

#[test]
fn a_previous_layout_can_clear_outputs_even_when_the_current_paths_are_unknown() {
    let project = inherited_project();
    let repo = &project.sample.repo;
    fs::write(
        repo.join("tsconfig.json"),
        r#"{"extends":"./generated/settings.json"}"#,
    )
    .unwrap();
    let generate = repo.join("generate");
    let mut script = fs::read_to_string(&generate).unwrap();
    script.push_str(
        r#"
base=../base
if [ "$VARIANT" = debug ]; then base=../base.json; fi
printf '{"extends":"%s"}' "$base" > generated/settings.json
"#,
    );
    fs::write(generate, script).unwrap();
    let mut command = project.controlled_compiler();
    variant(&mut command, "debug", "normal");
    let generated = project.checkout().join("dist/generated");
    assert!(generated.join("debug.js").is_file());

    variant(command.args(["-p", "."]), "release", "fail");
    assert!(generated.join("release.js").is_file());
    assert!(!generated.join("debug.js").exists());
    variant(&mut command, "preview", "fail");
    assert!(generated.join("preview.js").is_file());
    assert!(!generated.join("release.js").exists());
}

#[test]
fn unknown_compiler_outputs_leave_unrelated_caches_alone() {
    let project = unresolved_project();
    let config = project.sample.repo.join("warm.json5");
    fs::write(config, r#"{resetOnRevisionChange: ["other-cache"]}"#).unwrap();
    project.sample.warm(&[
        "run",
        "--",
        "sh",
        "-ec",
        "mkdir other-cache; echo kept > other-cache/token",
    ]);
    run(project.controlled_compiler().env("INSPECTION", "fail"));
    assert_eq!(
        project
            .sample
            .warm(&["run", "--", "cat", "other-cache/token"])
            .trim(),
        "kept"
    );
}

#[test]
fn failed_inspection_preserves_the_released_build_record_format() {
    let project = variant_project();
    let mut command = project.controlled_compiler();
    variant(&mut command, "debug", "fail");
    let record = build_record(&project);
    let compiler = &record["typescript"];
    let invocation: Value = serde_json::from_str(compiler["invocation"].as_str().unwrap()).unwrap();
    let executable = Path::new(command.get_args().last().unwrap());
    assert_eq!(invocation, json!(["", [executable]]));

    let key = compiler["state"]["optionsKey"].as_str().unwrap();
    assert_eq!(key.len(), 64);
    assert!(key.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(
        compiler["state"],
        json!({
            "optionsKey": key,
            "buildInfo": "state/build.data",
            "outputDirectories": ["dist"],
            "noEmit": false
        })
    );

    let unresolved = unresolved_project();
    run(unresolved.controlled_compiler().env("INSPECTION", "fail"));
    assert!(build_record(&unresolved)["typescript"].is_null());
}

fn build_record(project: &TypeScriptProject) -> Value {
    let path = project
        .sample
        .repo
        .join(".git/warm/build-1.last-build.json");
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn unresolved_project() -> TypeScriptProject {
    let project = project_with_implicit_build_info();
    let repo = &project.sample.repo;
    fs::rename(repo.join("tsconfig.json"), repo.join("base.json")).unwrap();
    fs::write(repo.join("tsconfig.json"), r#"{"extends":"./base"}"#).unwrap();
    project
}

fn variant(command: &mut Command, name: &str, inspection: &str) -> String {
    run(command.env("VARIANT", name).env("INSPECTION", inspection))
}

fn run(command: &mut Command) -> String {
    success(command.output().unwrap())
}

fn project_with_implicit_build_info() -> TypeScriptProject {
    let mut settings = options();
    settings.as_object_mut().unwrap().remove("tsBuildInfoFile");
    TypeScriptProject::new(&settings)
}

fn inherited_project() -> TypeScriptProject {
    let project = variant_project();
    let repo = &project.sample.repo;

    fs::rename(repo.join("tsconfig.json"), repo.join("base.json")).unwrap();
    fs::write(repo.join("tsconfig.json"), r#"{"extends":"./base.json"}"#).unwrap();
    fs::write(repo.join(".gitignore"), "dist/\nstate/\n").unwrap();
    project
}

fn variant_project() -> TypeScriptProject {
    variant_project_with(options())
}

fn variant_project_with(mut settings: Value) -> TypeScriptProject {
    settings["rootDir"] = json!(".");

    let project = TypeScriptProject::new(&settings);
    let config = json!({
        "retain": ["cache"],
        "prepare": [
            {
                "inputs": ["generate"],
                "envInputs": ["VARIANT"],
                "outputs": ["generated"],
                "run": ["sh", "generate"]
            }
        ]
    });
    fs::write(project.sample.repo.join("warm.json5"), config.to_string()).unwrap();
    fs::write(
        project.sample.repo.join("main.ts"),
        "export { value } from './generated/entry';",
    )
    .unwrap();
    fs::write(
        project.sample.repo.join("generate"),
        r#"set -eu
mkdir -p generated
rm -f generated/debug.ts generated/release.ts
echo "export const value = '$VARIANT'" > "generated/$VARIANT.ts"
echo "export { value } from './$VARIANT'" > generated/entry.ts
"#,
    )
    .unwrap();

    project
}

#[test]
fn changing_compiler_options_reports_an_inaccessible_previous_output() {
    use std::os::unix::fs::PermissionsExt;

    let mut old = options();
    old["outDir"] = json!("old/build/dist");
    let project = TypeScriptProject::new(&old);
    let repo = &project.sample.repo;
    let preparation = json!({
        "prepare": [{
            "envInputs": ["BLOCK_OLD_OUTPUT"],
            "outputs": ["marker"],
            "run": ["sh", "-ec", r#"mkdir -p old; if [ "$BLOCK_OLD_OUTPUT" = yes ]; then chmod 000 old; fi; touch marker"#]
        }]
    });
    fs::write(repo.join("warm.json5"), preparation.to_string()).unwrap();
    let first = project
        .command()
        .env("BLOCK_OLD_OUTPUT", "no")
        .output()
        .unwrap();
    assert!(success(first).contains("old/build/dist/main.js"));
    let checkout = project.checkout();

    let new = json!({ "compilerOptions": options(), "files": ["main.ts"] });
    fs::write(repo.join("tsconfig.json"), new.to_string()).unwrap();
    let result = project
        .command()
        .env("BLOCK_OLD_OUTPUT", "yes")
        .output()
        .unwrap();
    fs::set_permissions(checkout.join("old"), fs::Permissions::from_mode(0o700)).unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        !result.status.success(),
        "the old output could not be cleared"
    );
    assert!(stderr.contains("old/build/dist"), "{stderr}");
}

#[test]
fn incremental_emit_reuses_outputs_and_removes_javascript_for_deleted_sources() {
    let project = TypeScriptProject::new(&options());
    fs::write(project.sample.repo.join("old.ts"), "export const old = 1").unwrap();

    let mut command = project.command_with_settings(&[]);
    assert!(run(&mut command).contains("dist/old.js"));
    assert!(!run(&mut command).contains("TSFILE:"));

    fs::remove_file(project.sample.repo.join("old.ts")).unwrap();
    fs::write(
        project.sample.repo.join("main.ts"),
        "export const value = 2",
    )
    .unwrap();
    run(&mut project.command_with_settings(&[]));

    let dist = project.checkout().join("dist");
    assert!(!dist.join("old.js").exists());
    assert!(
        fs::read_to_string(dist.join("main.js"))
            .unwrap()
            .contains("= 2")
    );
}

#[test]
fn intervening_command_removing_a_product_forces_recreation() {
    let project = TypeScriptProject::new(&options());
    fs::write(project.sample.repo.join(".gitignore"), "dist/\nstate/\n").unwrap();
    for mut command in [project.command(), project.controlled_compiler()] {
        command.env("INSPECTION", "fail");
        run(&mut command);
        project.compile(&["--version"]);
        project.sample.warm(&["run", "--", "rm", "dist/main.js"]);

        assert!(run(&mut command).contains("dist/main.js"));
        assert!(project.checkout().join("dist/main.js").is_file());
    }
}

#[test]
fn new_source_in_previous_output_directory_remains_visible_to_compiler() {
    let project = TypeScriptProject::new(&options());
    project.compile(&[]);
    fs::create_dir(project.sample.repo.join("dist")).unwrap();
    fs::write(
        project.sample.repo.join("dist/runtime.d.ts"),
        "export interface Answer { value: number }",
    )
    .unwrap();
    fs::write(
        project.sample.repo.join("main.ts"),
        "import type { Answer } from './dist/runtime'; export const result: Answer = { value: 1 };",
    )
    .unwrap();
    project.compile(&[]);

    let dist = project.checkout().join("dist");
    assert!(dist.join("runtime.d.ts").is_file());
    assert!(
        fs::read_to_string(dist.join("main.js"))
            .unwrap()
            .contains("value: 1")
    );
}

#[test]
fn switching_emit_modes_rebuilds_the_command_line_output_directory() {
    let project = TypeScriptProject::new(&options());
    let configure = |no_emit| {
        let mut opts = options();
        opts["noEmit"] = json!(no_emit);
        fs::write(
            project.sample.repo.join("tsconfig.json"),
            json!({ "compilerOptions": opts, "files": ["main.ts"] }).to_string(),
        )
        .unwrap();
    };

    let args = ["--outDir", "published"];
    configure(true);
    run(&mut project.command_with_settings(&args));

    let product = project.checkout().join("published/main.js");
    assert!(!product.exists());

    configure(false);
    let mut command = project.command_with_settings(&args);
    assert!(run(&mut command).contains("published/main.js"));
    assert!(product.exists());
    assert!(!run(&mut command).contains("TSFILE:"));

    configure(true);
    run(&mut project.command_with_settings(&args));

    assert!(!product.exists());
}

#[test]
fn build_after_a_source_deletion_exports_the_same_files_as_a_clean_build() {
    let project = TypeScriptProject::new(&options());
    let root = &project.sample.repo;
    fs::write(
        root.join("warm.json5"),
        r#"{ resetOnRevisionChange: ["state"], outputs: ["dist"] }"#,
    )
    .unwrap();
    fs::write(root.join("old.ts"), "export const old=true;").unwrap();
    fs::write(root.join("keep.ts"), "export const answer=42;").unwrap();

    let compile = || {
        project.sample.warm(&[
            "run",
            "--",
            "node",
            project.compiler.to_str().unwrap(),
            "-b",
        ])
    };
    compile();
    assert!(root.join("dist/old.js").is_file());

    fs::remove_file(root.join("old.ts")).unwrap();
    compile();
    assert!(!root.join("dist/old.js").exists());

    success(
        Command::new(&project.compiler)
            .current_dir(root)
            .args(["--outDir", "clean"])
            .output()
            .unwrap(),
    );

    assert_eq!(
        fs::read(root.join("dist/keep.js")).unwrap(),
        fs::read(root.join("clean/keep.js")).unwrap()
    );
}

#[test]
fn clearing_an_inherited_build_info_path_preserves_other_caches() {
    for cli in [false, true] {
        let project = TypeScriptProject::new(&options());
        let repo = &project.sample.repo;
        let mut settings = options();
        settings["tsBuildInfoFile"] = json!("other-cache/token");
        fs::write(
            repo.join("base.json"),
            json!({"compilerOptions": settings}).to_string(),
        )
        .unwrap();
        let mut config = json!({"extends": "./base.json", "files": ["main.ts"]});
        let mut command = project.controlled_compiler();
        if cli {
            command.args(["--tsBuildInfoFile", "null"]);
        } else {
            config["compilerOptions"] = json!({"tsBuildInfoFile": null});
        }
        fs::write(repo.join("tsconfig.json"), config.to_string()).unwrap();
        fs::write(
            repo.join("warm.json5"),
            "{resetOnRevisionChange: ['other-cache', 'null']}",
        )
        .unwrap();
        project.sample.warm(&[
            "run",
            "--",
            "sh",
            "-ec",
            "mkdir other-cache; echo keep > other-cache/token; echo keep > null",
        ]);
        let checkout = project.checkout();
        run(command.env("INSPECTION", "fail"));
        assert!(
            project
                .sample
                .warm(&["explain"])
                .contains("tsc --showConfig failed")
        );
        assert!(checkout.join("dist/tsconfig.tsbuildinfo").is_file());
        for name in ["other-cache/token", "null"] {
            assert_eq!(fs::read_to_string(checkout.join(name)).unwrap(), "keep\n");
        }
    }
}

#[test]
fn removing_a_retained_source_clears_its_exports() {
    for (first, second, args) in [
        ("normal", "timeout", &[][..]),
        ("fail", "timeout", &[][..]),
        ("normal", "normal", &["--tsBuildInfoFile", "null"][..]),
        ("normal", "fail", &["--tsBuildInfoFile", "null"][..]),
    ] {
        let project = TypeScriptProject::new(&options());
        let repo = &project.sample.repo;
        fs::write(
            repo.join("warm.json5"),
            "{retain: ['generated'], outputs: ['dist']}",
        )
        .unwrap();
        fs::write(repo.join(".gitignore"), "dist/\nstate/\n").unwrap();
        let mut settings = options();
        settings["rootDir"] = json!(".");
        let base = json!({"compilerOptions": settings, "include": ["**/*.ts"]});
        fs::write(repo.join("base.json"), base.to_string()).unwrap();
        fs::write(
            repo.join("tsconfig.json"),
            r#"{"extends":"./base.json","files":["main.ts"]}"#,
        )
        .unwrap();
        project
            .sample
            .warm(&["run", "--", "mkdir", "-p", "generated", "dist"]);
        let checkout = project.checkout();
        let source = checkout.join("generated/old.ts");
        fs::write(&source, "export const old = 1;").unwrap();
        let mut command = project.controlled_compiler();
        run(command.args(args).env("INSPECTION", first));
        let output = repo.join("dist/generated/old.js");
        assert!(output.is_file());
        fs::remove_file(source).unwrap();
        run(command.env("INSPECTION", second));
        if second == "timeout" {
            assert!(project.sample.warm(&["explain"]).contains("timed out"));
        }
        assert!(!output.exists(), "{first} then {second} with {args:?}");
        if args.is_empty() {
            assert_clean_emit(&project, &repo.join("dist"));
        } else {
            assert!(repo.join("dist/tsconfig.tsbuildinfo").is_file());
            assert!(repo.join("dist/main.js").is_file());
        }
        run(command.env("INSPECTION", "normal"));
        assert!(!output.exists());
    }
}

#[test]
fn a_wrapper_can_redirect_outputs_across_repeated_inspection_failures() {
    for first in ["normal", "fail"] {
        let project = TypeScriptProject::new(&options());
        let repo = &project.sample.repo;
        fs::write(repo.join(".gitignore"), "dist/\nstate/\npublished/\n").unwrap();
        fs::write(
            repo.join("warm.json5"),
            "{resetOnRevisionChange: ['dist'], outputs: ['published']}",
        )
        .unwrap();
        project.sample.warm(&[
            "run",
            "--",
            "sh",
            "-ec",
            "mkdir dist published; echo keep > dist/token",
        ]);
        let checkout = project.checkout();
        let compiler = compiler_script(
            &project.sample,
            r#"#!/bin/sh
for arg do
    if [ "$arg" = --showConfig ]; then
        if [ "$INSPECTION" = fail ]; then exit 1; fi
        exec cat "$SETTINGS"
    fi
done
exec "$REAL_TSC" "$@" --outDir published --sourceMap "$MAPS"
"#,
        );
        let mut command = project.command_with(&compiler);
        command.env("REAL_TSC", &project.compiler);
        let mut compile = |inspection, maps| {
            if inspection == "normal" {
                command.env(
                    "SETTINGS",
                    project.settings_file(
                        &["--outDir", "published", "--sourceMap", maps],
                        "settings.json",
                    ),
                );
            }
            run(command.env("INSPECTION", inspection).env("MAPS", maps));
            assert_eq!(project.checkout(), checkout);
            assert_eq!(
                fs::read_to_string(checkout.join("dist/token")).unwrap(),
                "keep\n"
            );
        };
        compile(first, "true");
        compile("fail", "true");
        assert!(repo.join("published/main.js.map").is_file());
        if first == "normal" {
            for inspection in ["fail", "normal"] {
                compile(inspection, "false");
                for root in [&checkout, repo] {
                    let js = root.join("published/main.js");
                    assert!(
                        !fs::read_to_string(&js)
                            .unwrap()
                            .contains("sourceMappingURL")
                    );
                    assert!(!js.with_extension("js.map").exists());
                }
            }
        }
    }
}

#[test]
fn switching_source_map_flags_removes_the_previous_maps_from_both_trees() {
    for inspection in ["normal", "fail"] {
        let project = TypeScriptProject::new(&options());
        let repo = &project.sample.repo;
        fs::write(repo.join("warm.json5"), "{outputs: ['dist']}").unwrap();
        let mut initial = project.command_with_settings(&["--sourceMap", "true"]);
        run(&mut initial);
        let checkout = project.checkout();
        assert!(repo.join("dist/main.js.map").is_file());
        let mut changed = project.command_with_settings(&["--sourceMap", "false"]);
        run(changed.env("INSPECTION", inspection));
        assert_eq!(project.checkout(), checkout);
        assert_clean_emit(&project, &checkout.join("dist"));
        assert_clean_emit(&project, &repo.join("dist"));
    }
}

#[test]
fn changing_the_declaration_directory_clears_only_the_shared_javascript() {
    for inspection in ["normal", "fail"] {
        let project = TypeScriptProject::new(&options());
        let repo = &project.sample.repo;
        fs::write(repo.join(".gitignore"), "dist/\nstate/\nfirst/\nsecond/\n").unwrap();
        let mut command = project.command_with_settings(&[
            "--sourceMap",
            "true",
            "--declaration",
            "--declarationDir",
            "first",
        ]);
        run(&mut command);
        let checkout = project.checkout();
        let original = fs::read(checkout.join("first/main.d.ts")).unwrap();
        assert!(checkout.join("dist/main.js.map").is_file());

        let mut command = project.command_with_settings(&[
            "--sourceMap",
            "false",
            "--declaration",
            "--declarationDir",
            "second",
        ]);
        run(command.env("INSPECTION", inspection));
        assert_eq!(project.checkout(), checkout);
        assert!(!checkout.join("dist/main.js.map").exists());
        for dir in ["first", "second"] {
            assert_eq!(
                fs::read(checkout.join(dir).join("main.d.ts")).unwrap(),
                original
            );
        }
    }
}

#[test]
fn a_failed_inspection_cannot_claim_an_unused_directory() {
    let project = TypeScriptProject::new(&options());
    let repo = &project.sample.repo;
    fs::write(repo.join("warm.json5"), "{resetOnRevisionChange: ['dist']}").unwrap();
    project.sample.warm(&["run", "--", "mkdir", "dist"]);
    let compiler = compiler_script(
        &project.sample,
        r#"#!/bin/sh
for arg do if [ "$arg" = --showConfig ]; then exit 1; fi; done
exec "$REAL_TSC" "$@" --outDir published
"#,
    );
    let mut command = project.command_with(&compiler);
    command.env("REAL_TSC", &project.compiler);
    run(&mut command);
    let checkout = project.checkout();
    let marker = checkout.join("dist/token");
    fs::write(&marker, "keep").unwrap();
    run(&mut command);
    assert_eq!(fs::read_to_string(marker).unwrap(), "keep");
}

#[test]
fn a_launcher_can_disable_incremental_emit_without_changing_the_project() {
    let project = project_with_implicit_build_info();
    let compiler = compiler_script(
        &project.sample,
        r#"#!/bin/sh
exec "$REAL_TSC" "$@" --sourceMap "$INCREMENTAL" --incremental "$INCREMENTAL"
"#,
    );
    let mut command = project.command_with(&compiler);
    command.env("REAL_TSC", &project.compiler);
    run(command.env("INCREMENTAL", "true"));
    let checkout = project.checkout();
    let map = checkout.join("dist/main.js.map");
    assert!(map.is_file());
    run(command.env("INCREMENTAL", "false"));
    assert_eq!(project.checkout(), checkout);
    assert!(!map.exists());
    assert!(
        !fs::read_to_string(checkout.join("dist/main.js"))
            .unwrap()
            .contains("sourceMappingURL")
    );
}

#[test]
fn inspection_preserves_the_launcher_path_and_clears_unverified_outputs_on_timeout() {
    let project = TypeScriptProject::new(&options());
    let compiler = compiler_script(
        &project.sample,
        r#"#!/bin/sh
for arg do
    if [ "$arg" = --showConfig ]; then
        case "$0" in */.bin/tsc) ;; *) exit 1 ;; esac
        if [ "$STALL" = yes ]; then exec sleep 12; fi
        exec cat "$SETTINGS"
    fi
done
exec "$REAL_TSC" "$@" --sourceMap "$MAPS"
"#,
    );
    let bin = project.sample.root.path().join(".bin");
    fs::create_dir(&bin).unwrap();
    let alias = bin.join("tsc");
    std::os::unix::fs::symlink(compiler, &alias).unwrap();
    let mut command = project.command_with(&alias);
    command.env("REAL_TSC", &project.compiler);
    let enabled = project.settings_file(&["--sourceMap", "true"], "enabled.json");
    let disabled = project.settings_file(&["--sourceMap", "false"], "disabled.json");
    for stall in ["no", "yes"] {
        run(command
            .env("MAPS", "true")
            .env("STALL", "no")
            .env("SETTINGS", &enabled));
        let checkout = project.checkout();
        let map = checkout.join("dist/main.js.map");
        assert!(map.is_file());
        run(command
            .env("MAPS", "false")
            .env("STALL", stall)
            .env("SETTINGS", &disabled));
        assert_eq!(project.checkout(), checkout);
        assert!(!map.exists());
        let report: Value =
            serde_json::from_str(&project.sample.warm(&["explain", "--json"])).unwrap();
        let error = &report["reuse"]["compilerInspectionError"];
        if stall == "yes" {
            assert!(error.as_str().unwrap().contains("timed out"));
        } else {
            assert!(error.is_null(), "{error}");
        }
    }
}

#[test]
fn a_wrapper_can_move_build_info_during_repeated_timeouts() {
    let project = TypeScriptProject::new(&options());
    let repo = &project.sample.repo;
    fs::write(repo.join(".gitignore"), "state/\npublished/\n").unwrap();
    fs::write(
        repo.join("warm.json5"),
        "{outputs: ['published'], retain: ['cache']}",
    )
    .unwrap();
    let compiler = compiler_script(
        &project.sample,
        r#"#!/bin/sh
for arg do
    if [ "$arg" = --showConfig ]; then
        if [ "$STALL" = yes ]; then exec sleep 12; fi
        exec cat "$SETTINGS"
    fi
done
exec "$REAL_TSC" "$@" --outDir published --tsBuildInfoFile "$INFO" --sourceMap "$MAPS"
"#,
    );
    let mut command = project.command_with(&compiler);
    command.env("REAL_TSC", &project.compiler);
    let mut compile = |stall, info, maps| {
        if stall == "no" {
            command.env(
                "SETTINGS",
                project.settings_file(
                    &[
                        "--outDir",
                        "published",
                        "--tsBuildInfoFile",
                        info,
                        "--sourceMap",
                        maps,
                    ],
                    "settings.json",
                ),
            );
        }
        run(command
            .env("STALL", stall)
            .env("INFO", info)
            .env("MAPS", maps));
        if stall == "yes" {
            assert!(project.sample.warm(&["explain"]).contains("timed out"));
        }
    };
    compile("no", "state/original", "true");
    let checkout = project.checkout();
    fs::create_dir(checkout.join("cache")).unwrap();
    fs::write(checkout.join("cache/token"), "keep").unwrap();
    compile("yes", "state/moved", "true");
    assert!(checkout.join("state/moved").is_file());
    let js = fs::read(repo.join("published/main.js")).unwrap();
    assert!(repo.join("published/main.js.map").is_file());
    compile("yes", "state/moved", "true");
    assert_eq!(fs::read(repo.join("published/main.js")).unwrap(), js);
    for stall in ["yes", "no"] {
        compile(stall, "state/moved", "false");
        assert_eq!(project.checkout(), checkout);
        for root in [&checkout, repo] {
            let output = root.join("published/main.js");
            assert!(
                !fs::read_to_string(&output)
                    .unwrap()
                    .contains("sourceMappingURL")
            );
            assert!(
                !output.with_extension("js.map").exists(),
                "stale map in {}",
                root.display()
            );
        }
        assert_eq!(
            fs::read_to_string(checkout.join("cache/token")).unwrap(),
            "keep"
        );
    }
}

#[test]
fn pool_listing_and_builds_validate_saved_compiler_state_before_reuse() {
    let project = TypeScriptProject::new(&options());
    run(project
        .command_with_settings(&[])
        .env("INSPECTION", "normal"));
    let record = project
        .sample
        .repo
        .join(".git/warm/build-1.last-build.json");
    let valid = build_record(&project);
    assert_eq!(valid["typescript"]["origin"], "verified");
    let product = project.checkout().join("dist/main.js");
    let original = fs::read(&product).unwrap();
    for (key, value) in [("buildInfo", "../main.ts"), ("optionsKey", "invalid")] {
        let mut bad = valid.clone();
        bad["typescript"]["state"][key] = json!(value);
        fs::write(&record, bad.to_string()).unwrap();
        for args in [&["pool", "list", "--json"][..], &["run", "--", "true"]] {
            let result = project.sample.cmd().args(args).output().unwrap();
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(
                !result.status.success() && error.contains("build-1.last-build.json"),
                "{error}"
            );
            assert_eq!(fs::read(&product).unwrap(), original);
        }
    }
    fs::write(record, valid.to_string()).unwrap();
    project.sample.warm(&["pool", "list", "--json"]);
}

#[test]
fn duplicate_compiler_fields_stop_listing_and_building_before_reuse() {
    let project = TypeScriptProject::new(&options());
    run(&mut project.command_with_settings(&[]));
    let record = project
        .sample
        .repo
        .join(".git/warm/build-1.last-build.json");
    let valid = fs::read_to_string(&record).unwrap();
    for (key, invalid) in [
        ("typescript", "{}"),
        ("optionsKey", r#""invalid""#),
        ("buildInfo", r#""../main.ts""#),
    ] {
        let field = format!(r#""{key}":"#);
        let duplicate = valid.replacen(&field, &format!("{field}{invalid},{field}"), 1);
        fs::write(&record, &duplicate).unwrap();
        for args in [&["pool", "list", "--json"][..], &["run", "--", "true"]] {
            let result = project.sample.cmd().args(args).output().unwrap();
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(
                !result.status.success() && error.contains("build-1.last-build.json"),
                "{key}: {error}"
            );
            assert_eq!(fs::read_to_string(&record).unwrap(), duplicate);
        }
    }
}

#[test]
fn incomplete_incremental_outputs_are_rebuilt_before_delivery() {
    for inspection in ["stock", "normal", "timeout"] {
        let project = TypeScriptProject::new(&options());
        let repo = &project.sample.repo;
        let mut settings = options();
        settings["sourceMap"] = json!(true);
        settings["rootDir"] = json!(".");
        fs::create_dir(repo.join("src")).unwrap();
        fs::rename(repo.join("main.ts"), repo.join("src/main.ts")).unwrap();
        fs::write(
            repo.join("tsconfig.json"),
            json!({"compilerOptions": settings,"files":["src/main.ts"]}).to_string(),
        )
        .unwrap();
        fs::write(repo.join("warm.json5"), "{outputs:['dist']}").unwrap();
        let mut command = if inspection == "stock" {
            project.command()
        } else {
            project.command_with_settings(&[])
        };
        let product = Path::new("dist/src/main.js");
        run(&mut command);
        let checkout = project.checkout();
        let expected = fs::read(repo.join(product)).unwrap();
        assert!(!run(&mut command).contains("TSFILE:"));
        fs::remove_file(checkout.join(product)).unwrap();
        assert!(checkout.join(product.with_extension("js.map")).exists());
        assert!(run(command.env("INSPECTION", inspection)).contains("dist/src/main.js"));
        if inspection == "timeout" {
            assert!(project.sample.warm(&["explain"]).contains("timed out"));
        }
        assert_eq!(project.checkout(), checkout);
        if inspection == "stock" {
            assert_eq!(fs::read(repo.join(product)).unwrap(), expected);
            fs::write(checkout.join(product), vec![b'x'; expected.len()]).unwrap();
            run(&mut command);
        }
        for root in [repo, &checkout] {
            assert_eq!(fs::read(root.join(product)).unwrap(), expected);
        }
    }
}

#[test]
fn switching_back_to_a_project_clears_its_obsolete_source_maps() {
    for (inspection, intervening) in [
        ("normal", &[][..]),
        ("timeout", &[][..]),
        ("normal", &["-p", "other.json"]),
        ("timeout", &["-p", "other.json"]),
        ("normal", &["--outDir", "other"]),
        ("timeout", &["--noEmit"]),
    ] {
        let other_project = intervening.contains(&"other.json") || intervening.contains(&"other");
        let project = TypeScriptProject::new(&options());
        let repo = &project.sample.repo;
        fs::write(repo.join("warm.json5"), "{poolSize:1, outputs:['dist']}").unwrap();
        fs::write(repo.join(".gitignore"), "dist/\nstate/\nother/\n").unwrap();
        let other = json!({
            "extends": "./tsconfig.json",
            "compilerOptions": {"outDir":"other","tsBuildInfoFile":"state/other.info"}
        });
        fs::write(repo.join("other.json"), other.to_string()).unwrap();
        let mut initial = project.command_with_settings(&["--sourceMap", "true"]);
        if intervening.is_empty() {
            initial.env("INSPECTION", inspection);
        }
        run(&mut initial);
        let checkout = project.checkout();
        assert!(repo.join("dist/main.js.map").exists());
        if intervening.is_empty() {
            project.sample.warm(&["run", "--", "true"]);
        } else {
            run(&mut project.command_with_settings(intervening));
        }
        if other_project {
            assert!(checkout.join("other/main.js").exists());
        }
        let mut changed = project.command_with_settings(&["--sourceMap", "false"]);
        run(changed.env("INSPECTION", inspection));
        if inspection == "timeout" {
            assert!(project.sample.warm(&["explain"]).contains("timed out"));
        }
        assert_eq!(checkout, project.checkout());
        if other_project {
            assert!(checkout.join("other/main.js").exists());
        }
        for root in [repo, &checkout] {
            assert_clean_emit(&project, &root.join("dist"));
        }
    }
}

#[test]
fn switching_back_to_a_project_preserves_files_written_by_another_command() {
    let project = TypeScriptProject::new(&options());
    let repo = &project.sample.repo;
    fs::write(repo.join("warm.json5"), "{poolSize:1, outputs:['dist']}").unwrap();
    fs::write(repo.join(".gitignore"), "dist/\nstate/\n").unwrap();
    fs::write(repo.join("extra.ts"), "export const extra = 2;").unwrap();
    project.compile(&["--sourceMap", "true"]);
    let checkout = project.checkout();
    assert!(checkout.join("dist/extra.js.map").is_file());
    project.sample.warm(&[
        "run",
        "--",
        "sh",
        "-ec",
        "echo asset > dist/asset.txt; echo replaced > dist/extra.js.map; rm dist/main.js",
    ]);
    for _ in 0..2 {
        project.sample.warm(&["run", "--", "true"]);
        project.compile(&["--sourceMap", "false"]);
        assert_eq!(project.checkout(), checkout);
        for root in [repo, &checkout] {
            let dist = root.join("dist");
            assert!(dist.join("main.js").is_file());
            assert!(!dist.join("main.js.map").exists());
            assert_eq!(
                fs::read_to_string(dist.join("asset.txt")).unwrap(),
                "asset\n"
            );
            assert_eq!(
                fs::read_to_string(dist.join("extra.js.map")).unwrap(),
                "replaced\n"
            );
        }
    }
}

#[test]
fn removing_build_info_between_commands_preserves_unrelated_files() {
    let project = TypeScriptProject::new(&options());
    let repo = &project.sample.repo;
    fs::write(repo.join(".gitignore"), "dist/\nstate/\n").unwrap();
    project.compile(&["--sourceMap", "true"]);
    let checkout = project.checkout();
    project.sample.warm(&[
        "run",
        "--",
        "sh",
        "-ec",
        "echo asset > dist/token; rm state/build.data",
    ]);
    project.compile(&["--sourceMap", "false"]);
    assert_eq!(project.checkout(), checkout);
    assert_eq!(fs::read(checkout.join("dist/token")).unwrap(), b"asset\n");
    assert!(!checkout.join("dist/main.js.map").exists());
    assert!(checkout.join("state/build.data").is_file());
}

#[test]
fn redirecting_build_info_preserves_assets_from_other_commands() {
    let project = TypeScriptProject::new(&options());
    fs::write(project.sample.repo.join(".gitignore"), "dist/\nstate/\n").unwrap();
    let compiler = compiler_script(
        &project.sample,
        r#"#!/bin/sh
for arg do if [ "$arg" = --showConfig ]; then exec sleep 12; fi; done
exec "$REAL_TSC" "$@" --tsBuildInfoFile state/hidden
"#,
    );
    let compile = |maps: &str| {
        run(project
            .command_with(&compiler)
            .env("REAL_TSC", &project.compiler)
            .args(["--sourceMap", maps]));
        assert!(project.sample.warm(&["explain"]).contains("timed out"));
    };
    compile("true");
    let checkout = project.checkout();
    assert!(checkout.join("dist/main.js.map").is_file());
    project
        .sample
        .warm(&["run", "--", "sh", "-ec", "echo asset > dist/token"]);
    compile("false");
    assert_eq!(project.checkout(), checkout);
    assert_eq!(fs::read(checkout.join("dist/token")).unwrap(), b"asset\n");
    assert!(!checkout.join("dist/main.js.map").exists());
    assert!(
        !fs::read_to_string(checkout.join("dist/main.js"))
            .unwrap()
            .contains("sourceMappingURL")
    );
}

#[test]
fn missing_output_inventory_forces_a_clean_build() {
    let project = TypeScriptProject::new(&options());
    let repo = &project.sample.repo;
    fs::write(repo.join("warm.json5"), "{poolSize:1, outputs:['dist']}").unwrap();
    fs::write(repo.join(".gitignore"), "dist/\nstate/\n").unwrap();
    project.compile(&["--sourceMap", "true"]);
    let checkout = project.checkout();
    assert!(repo.join("dist/main.js.map").is_file());
    fs::remove_file(repo.join(".git/warm/build-1.outputs.json.zst")).unwrap();
    project.compile(&["--sourceMap", "false"]);
    assert_eq!(project.checkout(), checkout);
    for root in [repo, &checkout] {
        assert_clean_emit(&project, &root.join("dist"));
    }
}

#[test]
fn switching_declaration_directories_removes_maps_from_the_returning_directory() {
    let project = TypeScriptProject::new(&options());
    let repo = &project.sample.repo;
    fs::write(
        repo.join("warm.json5"),
        "{poolSize:1, outputs:['dist','first']}",
    )
    .unwrap();
    fs::write(repo.join(".gitignore"), "dist/\nstate/\nfirst/\nsecond/\n").unwrap();
    let compile = |dir, maps| {
        project.compile(&[
            "--declaration",
            "--declarationDir",
            dir,
            "--declarationMap",
            maps,
        ]);
    };
    compile("first", "true");
    let checkout = project.checkout();
    assert!(repo.join("first/main.d.ts.map").is_file());
    compile("second", "true");
    let other = fs::read(checkout.join("second/main.d.ts.map")).unwrap();
    compile("first", "false");
    assert_eq!(project.checkout(), checkout);
    assert_eq!(
        fs::read(checkout.join("second/main.d.ts.map")).unwrap(),
        other
    );
    for root in [repo, &checkout] {
        assert!(root.join("first/main.d.ts").is_file());
        assert!(!root.join("first/main.d.ts.map").exists());
    }
}

#[test]
fn a_build_can_reuse_directories_from_two_earlier_commands() {
    for inspection in ["normal", "timeout"] {
        let project = TypeScriptProject::new(&options());
        let repo = &project.sample.repo;
        fs::write(repo.join("warm.json5"), "{poolSize:1, outputs:['dist']}").unwrap();
        fs::write(repo.join(".gitignore"), "dist/\nstate/\nother/\n").unwrap();
        project.compile(&["--sourceMap", "true"]);
        let checkout = project.checkout();
        project.compile(&["--outDir", "other", "--sourceMap", "true"]);
        assert!(checkout.join("dist/main.js.map").is_file());
        assert!(checkout.join("other/main.js.map").is_file());
        let mut command = project.command_with_settings(&[
            "--sourceMap",
            "false",
            "--declaration",
            "--declarationDir",
            "other",
        ]);
        run(command.env("INSPECTION", inspection));
        if inspection == "timeout" {
            assert!(project.sample.warm(&["explain"]).contains("timed out"));
        }
        assert_eq!(project.checkout(), checkout);
        assert!(checkout.join("other/main.d.ts").is_file());
        assert!(!checkout.join("other/main.js.map").exists());
        assert!(!checkout.join("other/main.js").exists());
        for root in [repo, &checkout] {
            assert_clean_emit(&project, &root.join("dist"));
        }
    }
}

#[test]
fn a_link_in_an_output_directory_does_not_block_an_unrelated_command() {
    let project = TypeScriptProject::new(&options());
    let repo = &project.sample.repo;
    fs::write(repo.join(".gitignore"), "dist/\nstate/\n").unwrap();
    project.sample.warm(&[
        "run",
        "--",
        "sh",
        "-ec",
        "mkdir dist; ln -s ../main.ts dist/link",
    ]);
    let checkout = project.checkout();
    project.compile(&["--sourceMap", "true"]);
    assert_eq!(
        project
            .sample
            .warm(&["run", "--", "cat", "dist/link"])
            .trim(),
        fs::read_to_string(repo.join("main.ts")).unwrap()
    );
    project.compile(&["--sourceMap", "false"]);
    assert_eq!(project.checkout(), checkout);
    assert_eq!(
        fs::read_link(checkout.join("dist/link")).unwrap(),
        Path::new("../main.ts")
    );
    assert!(!checkout.join("dist/main.js.map").exists());
}
