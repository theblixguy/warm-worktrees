use super::{assert_clean_emit, run};
use crate::typescript::{TypeScriptProject, options};
use serde_json::json;
use std::fs;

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
