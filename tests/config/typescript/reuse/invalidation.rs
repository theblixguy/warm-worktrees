use super::Build;
use crate::support::success;
use crate::typescript::{TypeScriptProject, options};
use serde_json::{Value, json};
use std::fs;
use std::process::Command;

#[test]
fn unchanged_builds_skip_inspection_but_run_the_compiler() {
    let mut build = Build::new();
    assert!(build.run().contains("dist/main.js"));
    assert!(!build.reused_settings());
    let output = build.run();
    assert!(output.contains("main.ts"));
    assert!(!output.contains("TSFILE:"));
    assert!(build.reused_settings());

    let product = build.project.checkout().join("dist/main.js");
    let expected = fs::read(&product).unwrap();
    fs::remove_file(&product).unwrap();
    assert!(build.run().contains("dist/main.js"));
    assert_eq!(fs::read(&product).unwrap(), expected);
    assert!(build.reused_settings());

    let repo = &build.project.sample.repo;
    fs::write(repo.join("main.ts"), "export const answer = 42;").unwrap();
    assert!(build.run().contains("dist/main.js"));
    assert!(!build.reused_settings());
    let checkout = build.project.checkout();
    assert!(
        fs::read_to_string(checkout.join("dist/main.js"))
            .unwrap()
            .contains("42")
    );
    fs::remove_file(checkout.join("state/build.data")).unwrap();
    assert!(build.run().contains("TSFILE:"));
    assert!(!build.reused_settings());
}

#[test]
fn type_checking_reinspects_changed_inputs_with_the_build_info_in_place() {
    let mut build = Build::new();
    build.command.arg("--noEmit");
    assert!(build.run().contains("state/build.data"));
    assert!(!build.run().contains("TSFILE:"));
    assert!(build.reused_settings());
    fs::write(
        build.project.sample.repo.join("main.ts"),
        "export const value = 2;",
    )
    .unwrap();
    assert!(build.run().contains("state/build.data"));
    assert!(!build.reused_settings());
}

#[test]
fn switching_project_syntax_reinspects_even_with_retained_outputs() {
    let mut build = Build::new();
    fs::write(
        build.project.sample.repo.join("warm.json5"),
        "{resetOnRevisionChange: ['dist', 'state']}",
    )
    .unwrap();
    build.run();
    build.run();
    build.command.args(["--project", "tsconfig.json"]);
    assert!(!build.run().contains("TSFILE:"));
    assert!(!build.reused_settings());
}

#[test]
fn rerunning_preparation_reinspects_unchanged_sources() {
    let mut build = Build::new();
    let repo = &build.project.sample.repo;
    fs::write(
        repo.join("generate"),
        r#"mkdir -p generated
echo "$VARIANT" > generated/mode"#,
    )
    .unwrap();
    fs::write(
        repo.join("warm.json5"),
        r"{
            prepare: [{inputs: ['generate'], envInputs: ['VARIANT'],
                       outputs: ['generated'], run: ['sh', 'generate']}]
        }",
    )
    .unwrap();
    build.command.env("VARIANT", "first");
    build.run();
    build.run();
    assert!(!build.run().contains("TSFILE:"));
    let mode = build.project.checkout().join("generated/mode");
    assert_eq!(fs::read_to_string(&mode).unwrap(), "first\n");
    assert!(build.reused_settings());
    build.command.env("VARIANT", "second");
    assert!(build.run().contains("dist/main.js"));
    assert_eq!(fs::read_to_string(mode).unwrap(), "second\n");
    assert!(!build.reused_settings());
}

#[test]
fn an_inspection_failure_requires_a_successful_retry_before_reuse() {
    for failure in [
        "process.exit(1)",
        "await new Promise(resolve => setTimeout(resolve, 12000))",
    ] {
        let mut build = Build::new();
        let launcher = build.modules.join("typescript/lib/tsc.js");
        let original = fs::read_to_string(&launcher).unwrap();
        fs::write(&launcher, format!("{original}\nimport './failure.js';")).unwrap();
        fs::write(
            launcher.with_file_name("failure.js"),
            format!("if (process.argv.includes('--showConfig')) {failure};"),
        )
        .unwrap();
        assert!(build.run().contains("dist/main.js"));
        let error = build.inspection_error().unwrap();
        if failure.starts_with("await") {
            assert!(error.contains("timed out"), "{error}");
        }
        fs::write(launcher, original).unwrap();
        assert!(build.run().contains("dist/main.js"));
        assert!(!build.reused_settings());
        assert!(!build.run().contains("TSFILE:"));
        assert!(build.reused_settings());
    }
}

#[test]
fn the_compiler_can_use_the_full_four_mib_for_settings() {
    let limit = 4 * 1024 * 1024;
    for bytes in [limit, limit + 1] {
        let mut build = Build::new();
        build.project.sample.warm(&["run", "--", "true"]);
        let checkout = build.project.checkout();
        let base = checkout.join("base.json");
        let mut config: Value = serde_json::from_slice(&fs::read(&base).unwrap()).unwrap();
        config["compilerOptions"]["paths"] = json!({"unused": ["./x"]});
        fs::write(&base, config.to_string()).unwrap();
        let output = success(
            Command::new(&build.project.compiler)
                .arg("--showConfig")
                .current_dir(&checkout)
                .output()
                .unwrap(),
        );
        config["compilerOptions"]["paths"]["unused"][0] =
            json!(format!("./x{}", "x".repeat(bytes - output.len())));
        fs::write(
            build.project.sample.repo.join("base.json"),
            config.to_string(),
        )
        .unwrap();
        build.check_incremental_emit();
        if bytes == limit {
            assert_eq!(build.inspection_error(), None);
            assert!(build.reused_settings());
        } else {
            assert_eq!(
                build.inspection_error().as_deref(),
                Some("Compiler settings too large")
            );
            assert!(!build.reused_settings());
        }
    }
}

#[test]
fn removing_a_retained_source_from_a_glob_removes_its_javascript() {
    let project = TypeScriptProject::new(&options());
    let repo = &project.sample.repo;
    fs::write(repo.join("warm.json5"), "{retain: ['generated']}").unwrap();
    let mut settings = options();
    settings["rootDir"] = json!(".");
    let base = json!({"compilerOptions": settings, "include": ["**/*.ts"]});
    fs::write(repo.join("base.json"), base.to_string()).unwrap();
    let config = json!({"extends": "./base.json", "files":["main.ts"]});
    fs::write(repo.join("tsconfig.json"), config.to_string()).unwrap();
    project
        .sample
        .warm(&["run", "--", "mkdir", "-p", "generated"]);
    let checkout = project.checkout();
    let source = checkout.join("generated/old.ts");
    fs::write(&source, "export const old = true;").unwrap();
    project.compile(&[]);
    let output = checkout.join("dist/generated/old.js");
    assert!(output.is_file());
    fs::remove_file(source).unwrap();
    project.compile(&[]);
    assert!(!output.exists());
}
