use super::{project_with_implicit_build_info, run};
use crate::typescript::{TypeScriptProject, compiler_script, options};
use serde_json::Value;
use std::fs;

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
