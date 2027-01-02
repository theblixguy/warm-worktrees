use super::executable;
use crate::support::success;
use crate::{build, project};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

#[test]
fn project_script_matches_across_directories_but_a_namesake_does_not() {
    let repo = project(
        r#"{
            profiles: [
                {
                    executable: "./tools/build",
                    caches: [{ directory: ".objects", addOption: "--objects" }]
                }
            ]
        }"#,
    );
    for subdir in ["tools", "pkg"] {
        fs::create_dir(repo.repo.join(subdir)).unwrap();
        executable(
            &repo.repo.join(subdir).join("build"),
            "printf '<%s>\\n' \"$@\"",
        );
    }

    let run = |directory: &Path, tool: &str| {
        success(
            repo.cmd()
                .current_dir(directory)
                .args(["run", "--", tool, "compile"])
                .output()
                .unwrap(),
        )
    };

    let expected = "<--objects>\n<.objects>\n<compile>\n";
    assert_eq!(run(&repo.repo, "./tools/build"), expected);
    assert_eq!(run(&repo.repo.join("pkg"), "../tools/build"), expected);
    assert_eq!(run(&repo.repo.join("pkg"), "./build"), "<compile>\n");
}

#[test]
fn only_the_registered_relative_launcher_matches_the_compiler_name() {
    let repo = project(
        r#"{ profiles: [{
            executable: "tsc",
            caches: [{ directory: "cache", addOption: "--cache" }]
        }] }"#,
    );
    for path in ["pkg/node_modules/.bin", "pkg/other_node_modules/.bin"] {
        let bin = repo.repo.join(path);
        fs::create_dir_all(&bin).unwrap();
        executable(&bin.join("tsc"), "printf '%s\\n' \"$@\"");
    }

    assert_eq!(
        build(&repo, &["./pkg/node_modules/.bin/tsc", "build"]),
        "--cache\ncache\nbuild\n"
    );
    assert_eq!(
        build(&repo, &["./pkg/other_node_modules/.bin/tsc", "build"]),
        "build\n"
    );
}

#[test]
fn exact_script_profile_takes_precedence_and_rechecks_previous_cache_paths() {
    let repo = project(
        r#"{
            profiles: [
                {
                    executable: "pack",
                    caches: [{ directory: "generic", addOption: "--generic" }]
                },
                {
                    executable: "./tools/pack",
                    caches: [{ directory: "specific", addOption: "--specific" }]
                }
            ]
        }"#,
    );
    let tool = repo.root.path().join("pack");
    executable(&tool, "printf '%s\\n' \"$@\"");

    assert_eq!(
        build(&repo, &[tool.to_str().unwrap(), "build"]),
        "--generic\ngeneric\nbuild\n"
    );

    fs::create_dir(repo.repo.join("tools")).unwrap();
    let specific = repo.repo.join("tools/pack");
    fs::copy(&tool, &specific).unwrap();
    fs::write(repo.repo.join("generic"), "now source data").unwrap();

    assert_eq!(
        build(&repo, &[specific.to_str().unwrap(), "build"]),
        "--specific\nspecific\nbuild\n"
    );

    let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    assert_eq!(report["reuse"]["retain"], json!(["specific"]));
}

#[test]
fn direct_matching_command_injects_options_and_counts_exact_cache_remarks() {
    let repo = project(r#"{ retain: ["explicit-cache"] }"#);
    let tool = repo.root.path().join("xcodebuild");
    executable(
        &tool,
        r#"printf '<%s>\n' "$@"; printf 'Cache hit\r\nAlmost a Cache hit\n'; printf 'Cache miss' >&2"#,
    );

    let args = [
        tool.to_str().unwrap(),
        "-scheme",
        "app",
        "--",
        "-derivedDataPath",
        "literal",
    ];
    let stdout = build(&repo, &args);
    assert!(stdout.starts_with("<-derivedDataPath>\n<DerivedData>\n<-scheme>"));

    let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    assert_eq!(report["cache"], json!({ "hits": 1, "misses": 1 }));

    let stdout = build(&repo, &[tool.to_str().unwrap(), "-list"]);
    assert!(stdout.starts_with("<-list>\n"));
    let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    assert!(report["reuse"]["profile"].is_null());
    assert_eq!(report["cache"], json!({ "hits": 1, "misses": 1 }));

    fs::copy(&tool, repo.repo.join("xcodebuild")).unwrap();
    let stdout = build(&repo, &["./xcodebuild", "-scheme", "app"]);
    assert!(stdout.starts_with("<-scheme>\n"));

    let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    assert!(report.get("cache").is_none());
}

#[test]
fn preparation_matches_the_arguments_before_profile_defaults() {
    let repo = project(json!({
        "profiles": [{"executable": "./tool", "caches": [{"directory": "cache", "addOption": "--auto"}]}],
        "prepare": [
            {"when": {"executable": "./tool", "flags": ["--auto"]}, "inputs": ["input"],
             "outputs": ["flagged"], "run": ["touch", "flagged"]},
            {"when": {"executable": "./tool", "subcommands": ["build"]}, "inputs": ["input"],
             "outputs": ["verb"], "run": ["touch", "verb"]}
        ]
    }));
    executable(
        &repo.repo.join("tool"),
        r#"printf '%s\n' "$*"
if test -f flagged; then echo flagged; fi
if test -f verb; then echo verb; fi"#,
    );
    assert_eq!(
        build(&repo, &["./tool", "build"]),
        "--auto cache build\nverb\n"
    );
    assert!(build(&repo, &["./tool", "--auto", "cache", "build"]).contains("flagged\n"));
}
