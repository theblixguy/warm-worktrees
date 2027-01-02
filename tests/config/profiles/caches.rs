use super::executable;
use crate::support::{git, success};
use crate::{build, project};
use serde_json::{Value, json};
use std::fs;

#[test]
fn changing_diagnostics_and_checkout_preferences_preserves_the_build_cache() {
    let mut config = json!({
        "profiles": [{
            "executable": "sh",
            "caches": [{"directory": "cache"}],
            "remarks": {"hit": "hit", "miss": "miss"}
        }]
    });
    let repo = project(&config);
    build(
        &repo,
        &["sh", "-ec", "mkdir cache; echo reused > cache/result"],
    );

    config["profiles"][0]["remarks"]["hit"] = json!("reused");
    config["profiles"][0]["checkoutInputs"] = json!(["input"]);
    fs::write(repo.repo.join("warm.json5"), config.to_string()).unwrap();
    assert_eq!(build(&repo, &["sh", "-ec", "cat cache/result"]), "reused\n");
    let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    assert_eq!(report["cache"], json!({"hits": 1, "misses": 0}));
}

#[test]
fn retaining_derived_data_keeps_xcodes_default_path_without_copying_its_caches() {
    let repo = project(r#"{poolSize: 2, retain: ["DerivedData"]}"#);
    let tool = repo.root.path().join("xcodebuild");
    executable(
        &tool,
        r#"test "$1" = -derivedDataPath && test "$2" = DerivedData || exit 1
dir="$2/SDKStatCaches.noindex"
mkdir -p "$dir"
if test -f "$dir/previous"; then cat "$dir/previous"; fi
printf saved > "$dir/previous""#,
    );
    let run = || build(&repo, &[tool.to_str().unwrap(), "-scheme", "Sample"]);
    assert_eq!(run(), "");
    assert_eq!(run(), "saved");

    let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    git(
        &repo.repo,
        &["worktree", "lock", report["checkout"].as_str().unwrap()],
    );
    assert_eq!(run(), "");
}

#[test]
fn explain_distinguishes_a_source_conflict_from_a_non_matching_command() {
    let repo = project(
        r#"{profiles:[{executable:"cat",when:{flags:["-n"]},caches:[{directory:"objects"}]}]}"#,
    );
    fs::create_dir(repo.repo.join("objects")).unwrap();
    fs::write(repo.repo.join("objects/input"), "source").unwrap();
    assert!(build(&repo, &["cat", "-n", "objects/input"]).ends_with("source"));
    let explanation = repo.warm(&["explain"]);
    assert!(
        explanation.contains("objects/input") && explanation.contains("source file"),
        "{explanation}"
    );
    let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    assert_eq!(report["reuse"]["retain"], json!([]));
    assert_eq!(report["reuse"]["skippedCaches"][0]["path"], "objects");

    assert_eq!(build(&repo, &["cat", "objects/input"]), "source");
    let explanation = repo.warm(&["explain"]);
    assert!(
        !explanation.contains("Skipped cache") && !explanation.contains("Profile "),
        "{explanation}"
    );

    fs::remove_file(repo.repo.join("objects/input")).unwrap();
    build(&repo, &["cat", "-n", "input"]);
    let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    assert_eq!(report["reuse"]["retain"], json!(["objects"]));
    assert!(report["reuse"].get("skippedCaches").is_none());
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
fn cargo_reuses_the_target_directory_only_in_the_same_checkout() {
    let repo = project("{}");
    let tool = repo.root.path().join("cargo");
    executable(
        &tool,
        r#"if test -f cache/owner; then cat cache/owner; fi
mkdir -p cache
printf '%s' "$PWD" > cache/owner"#,
    );
    let cargo = tool.to_str().unwrap();
    let run = || {
        repo.warm(&[
            "run",
            "--raw",
            "--",
            cargo,
            "build",
            "--target-dir",
            "cache",
        ])
    };
    fs::create_dir(repo.repo.join("cache")).unwrap();
    fs::write(repo.repo.join("cache/owner"), "source").unwrap();
    assert_eq!(run(), "");

    let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    let first = report["checkout"].as_str().unwrap();
    fs::write(repo.repo.join("input"), "edited").unwrap();
    assert_eq!(run(), first);
    fs::remove_dir_all(repo.repo.join("cache")).unwrap();
    git(&repo.repo, &["worktree", "lock", first]);
    assert_eq!(run(), "");
}

#[test]
fn swift_restores_compiler_caches_without_previous_products() {
    let repo = project("{}");
    let tool = repo.root.path().join("swift");
    executable(
        &tool,
        r#"mkdir -p objects/out
cd objects/out
for file in ModuleCache.noindex/module Products/app; do
    if test -f "$file"; then cat "$file"; fi
    mkdir -p "$(dirname "$file")"
    echo "$file" > "$file"
done"#,
    );
    let pkg = repo.repo.join("pkg");
    fs::create_dir(&pkg).unwrap();
    let run = || {
        success(
            repo.cmd()
                .current_dir(&pkg)
                .env_remove("SWIFTPM_BUILD_DIR")
                .args([
                    "run",
                    "--",
                    tool.to_str().unwrap(),
                    "build",
                    "--scratch-path",
                    "objects",
                ])
                .output()
                .unwrap(),
        )
    };
    assert_eq!(run(), "");
    assert_eq!(run(), "ModuleCache.noindex/module\nProducts/app\n");

    let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    git(
        &repo.repo,
        &["worktree", "lock", report["checkout"].as_str().unwrap()],
    );
    assert_eq!(run(), "ModuleCache.noindex/module\n");

    let fresh: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    let restored = json!(["pkg/objects/out/ModuleCache.noindex"]);
    assert_eq!(fresh["reuse"]["restoredCaches"], restored);
    let history: Value = serde_json::from_str(&repo.warm(&["history", "--json"])).unwrap();
    assert_eq!(history[0]["reuse"]["restoredCaches"], restored);
    assert_eq!(history[1]["reuse"]["restoredCaches"], json!([]));
}
