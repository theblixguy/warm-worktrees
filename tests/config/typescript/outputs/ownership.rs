use super::{project_with_implicit_build_info, run, unresolved_project};
use crate::typescript::{TypeScriptProject, compiler_script, options};
use serde_json::json;
use std::fs;
use std::path::Path;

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
