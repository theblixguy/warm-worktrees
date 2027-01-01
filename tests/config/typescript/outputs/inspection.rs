use super::{
    assert_clean_emit, run, unresolved_project, variant, variant_project, variant_project_with,
};
use crate::support::success;
use crate::typescript::{TypeScriptProject, options};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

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

fn inherited_project() -> TypeScriptProject {
    let project = variant_project();
    let repo = &project.sample.repo;

    fs::rename(repo.join("tsconfig.json"), repo.join("base.json")).unwrap();
    fs::write(repo.join("tsconfig.json"), r#"{"extends":"./base.json"}"#).unwrap();
    fs::write(repo.join(".gitignore"), "dist/\nstate/\n").unwrap();
    project
}
