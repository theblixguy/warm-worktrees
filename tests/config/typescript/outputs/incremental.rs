use super::{assert_clean_emit, run, variant_project};
use crate::support::success;
use crate::typescript::{TypeScriptProject, options};
use serde_json::json;
use std::fs;
use std::process::Command;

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
