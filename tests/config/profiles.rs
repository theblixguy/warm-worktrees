use super::{
    build, project,
    support::{git, success},
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

#[test]
fn a_json5_profile_shares_cache_between_worktrees_and_preserves_explicit_arguments() {
    let repo = project(
        r#"{
            profiles: [
                {
                    executable: "pack",
                    caches: [{ directory: ".cache", addOption: "--cache" }]
                }
            ]
        }"#,
    );
    let tool = repo.root.path().join("pack");
    executable(
        &tool,
        r#"case "$1" in --cache) dir=$2; shift 2 ;; --cache=*) dir=${1#--cache=}; shift ;; esac
if test -f "$dir/input"; then echo hit; else echo miss; fi
mkdir -p "$dir"; cp input "$dir/input"; printf '<%s>\n' "$@""#,
    );

    let sibling = repo.root.path().join("sibling");
    git(
        &repo.repo,
        &["worktree", "add", "--detach", sibling.to_str().unwrap()],
    );

    let run = |worktree: &Path, flags: &[&str]| {
        success(
            repo.cmd()
                .current_dir(worktree)
                .args(["run", "--", tool.to_str().unwrap()])
                .args(flags)
                .args(["--", "--cache", "literal space", "$HOME", ""])
                .output()
                .unwrap(),
        )
    };

    let literal = "<-->\n<--cache>\n<literal space>\n<$HOME>\n<>\n";
    assert_eq!(run(&repo.repo, &[]), format!("miss\n{literal}"));
    assert_eq!(run(&sibling, &[]), format!("hit\n{literal}"));
    assert_eq!(
        run(&repo.repo, &["--cache=custom cache"]),
        format!("miss\n{literal}")
    );
    assert_eq!(
        run(&sibling, &["--cache", "custom cache"]),
        format!("hit\n{literal}")
    );
}

#[test]
fn installed_profiles_can_be_replaced_by_a_project_profile() {
    let repo = project("{}");
    let packed = repo.root.path().join("warm");
    success(
        std::process::Command::new("cp")
            .arg(env!("CARGO_BIN_EXE_warm"))
            .arg(&packed)
            .output()
            .unwrap(),
    );
    let tool = repo.root.path().join("xcodebuild");
    executable(&tool, "printf '<%s>\\n' \"$@\"");
    let run = || {
        success(
            std::process::Command::new(&packed)
                .current_dir(&repo.repo)
                .env("WARM_HOME", repo.root.path().join("machine"))
                .args(["run", "--", tool.to_str().unwrap(), "-scheme", "Demo"])
                .output()
                .unwrap(),
        )
    };
    assert!(run().starts_with("<-derivedDataPath>\n<DerivedData>\n"));

    fs::write(
        repo.repo.join("warm.json5"),
        r#"{
            profiles: [
                {
                    executable: "xcodebuild",
                    caches: [{ directory: "local", addOption: "--local-cache" }]
                }
            ]
        }"#,
    )
    .unwrap();
    assert!(run().starts_with("<--local-cache>\n<local>\n"));

    fs::create_dir(repo.repo.join("local")).unwrap();
    fs::write(repo.repo.join("local/input"), "protected").unwrap();
    git(&repo.repo, &["add", "local/input"]);

    assert_eq!(run(), "<-scheme>\n<Demo>\n");
}

#[test]
fn editing_worktrees_keep_retained_files_when_policy_changes() {
    let repo = project(r#"{ retain: ["cache"] }"#);
    let idle = PathBuf::from(repo.warm(&["acquire", "-b", "old-policy"]).trim());
    fs::create_dir(idle.join("cache")).unwrap();
    fs::write(idle.join("cache/artifact"), "keep").unwrap();
    success(
        repo.cmd()
            .current_dir(&idle)
            .arg("release")
            .output()
            .unwrap(),
    );
    fs::write(
        repo.repo.join("warm.json5"),
        r#"{ resetOnRevisionChange: ["cache"] }"#,
    )
    .unwrap();
    git(
        &repo.repo,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qam",
            "Change retention",
        ],
    );

    let next = PathBuf::from(repo.warm(&["acquire", "-b", "new-policy"]).trim());
    assert_ne!(next, idle);
    assert!(!next.join("cache").exists());
    assert_eq!(
        fs::read_to_string(idle.join("cache/artifact")).unwrap(),
        "keep"
    );
}

#[test]
fn only_warm_json5_controls_whether_a_build_can_start() {
    let repo = project("invalid]");
    let signal = repo.root.path().join("launched");
    let args = ["run", "--", "touch", signal.to_str().unwrap()];
    let failed = repo.cmd().args(args).output().unwrap();

    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("warm.json5"));
    assert!(!signal.exists());

    fs::rename(repo.repo.join("warm.json5"), repo.repo.join("warm.json")).unwrap();
    repo.warm(&args);

    assert!(signal.exists());
}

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
fn manifest_discovery_stops_at_checkout_and_finds_the_nearest_match() {
    let repo = project(
        r#"{
            profiles: [
                {
                    executable: "sh",
                    caches: [
                        {
                            directory: "objects",
                            manifest: { name: "manifest", search: "all" }
                        }
                    ]
                }
            ]
        }"#,
    );
    let pkg = repo.repo.join("pkg");
    let cwd = pkg.join("src");
    fs::create_dir_all(&cwd).unwrap();
    for dir in [&pkg, &repo.repo, repo.root.path()] {
        fs::write(dir.join("manifest"), "").unwrap();
    }

    repo.warm(&[
        "run",
        "--from",
        cwd.to_str().unwrap(),
        "--",
        "sh",
        "-ec",
        "true",
    ]);

    let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    assert_eq!(report["reuse"]["retain"], json!(["pkg/objects", "objects"]));
}

#[test]
fn the_last_manifest_alias_before_the_separator_selects_the_cache() {
    for (option, earlier) in [
        (json!("-p"), "-p=old/project"),
        (json!(["--project", "-p"]), "--project=old/project"),
    ] {
        let repo = project(json!({
            "profiles": [{
                "executable": "./tool",
                "caches": [{"directory": "objects", "manifest": {
                    "name": "project", "locationKind": "file",
                    "locationOption": option
                }}]
            }]
        }));
        executable(&repo.repo.join("tool"), "exit 0");
        for name in ["old", "current", "ignored"] {
            let dir = repo.repo.join(name);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("project"), "").unwrap();
        }

        build(
            &repo,
            &[
                "./tool",
                earlier,
                "-pcurrent/project",
                "--",
                "-pignored/project",
            ],
        );
        let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
        assert_eq!(report["reuse"]["retain"], json!(["current/objects"]));
    }
}

#[test]
fn cache_rule_precedence_stops_at_the_argument_separator() {
    let repo = project(
        r#"{
            env: { WARM_OBJECTS: "from-env" },
            profiles: [
                {
                    executable: "pack",
                    caches: [
                        {
                            directory: "default",
                            from: [{ env: "WARM_OBJECTS" }],
                            addOption: "--cache"
                        }
                    ]
                }
            ]
        }"#,
    );
    let tool = repo.root.path().join("pack");
    executable(&tool, "true");

    let run = |args: &[&str]| {
        let mut cmd = repo.cmd();
        cmd.args(["run", "--", tool.to_str().unwrap()]).args(args);
        success(cmd.output().unwrap());
        let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
        report["reuse"]["retain"].clone()
    };

    assert_eq!(
        run(&[
            "--cache=first",
            "--cache",
            "last",
            "--",
            "--cache=forwarded"
        ]),
        json!(["last"])
    );

    repo.warm(&["pool", "remove", "--all", "--yes"]);
    assert_eq!(run(&["--", "--cache=forwarded"]), json!(["from-env"]));

    repo.warm(&["pool", "remove", "--all", "--yes"]);
    assert_eq!(run(&["--cache=", "--", "--cache=forwarded"]), json!([]));
}

#[test]
fn inferred_cache_cannot_contain_or_traverse_a_staged_deletion() {
    let repo = project(
        r#"{
            profiles: [
                {
                    executable: "sh",
                    caches: [
                        { directory: "sources" },
                        { directory: "Sources/library/objects" },
                        { directory: "Sources/objects" }
                    ]
                }
            ]
        }"#,
    );
    let src = repo.repo.join("Sources");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("Library"), "keep").unwrap();
    git(&repo.repo, &["add", "Sources"]);
    git(
        &repo.repo,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "Track library",
        ],
    );
    git(&repo.repo, &["rm", "-q", "Sources/Library"]);
    build(&repo, &["sh", "-ec", "true"]);

    let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    assert_eq!(report["reuse"]["retain"], json!(["Sources/objects"]));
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

    fs::copy(&tool, repo.repo.join("xcodebuild")).unwrap();
    let stdout = build(&repo, &["./xcodebuild", "-scheme", "app"]);
    assert!(stdout.starts_with("<-scheme>\n"));

    let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    assert!(report.get("cache").is_none());
}

#[test]
fn new_checkouts_restore_only_the_selected_tools_relative_cache() {
    let repo = project("{}");
    let tool = repo.root.path().join("cargo");
    executable(
        &tool,
        "mkdir -p objects; if test -f objects/value; then cat objects/value; fi; printf built > objects/value",
    );
    fs::create_dir(repo.repo.join("pkg")).unwrap();
    fs::write(repo.repo.join("pkg/Cargo.toml"), "").unwrap();

    let pkg = repo.repo.join("pkg");
    let run = || {
        repo.warm(&[
            "run",
            "--from",
            pkg.to_str().unwrap(),
            "--",
            tool.to_str().unwrap(),
            "check",
            "--target-dir",
            "objects",
        ])
    };
    assert_eq!(run(), "");

    let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    git(
        &repo.repo,
        &["worktree", "lock", report["checkout"].as_str().unwrap()],
    );
    assert_eq!(run(), "built");

    let fresh: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    assert_eq!(fresh["reuse"]["restoredCaches"], json!(["pkg/objects"]));
    let history: Value = serde_json::from_str(&repo.warm(&["history", "--json"])).unwrap();
    assert_eq!(
        history[0]["reuse"]["restoredCaches"],
        json!(["pkg/objects"])
    );
    assert_eq!(history[1]["reuse"]["restoredCaches"], json!([]));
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

fn executable(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
