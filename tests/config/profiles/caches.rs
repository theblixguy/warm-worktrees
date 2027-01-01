use super::executable;
use crate::support::{git, success};
use crate::{build, project};
use serde_json::{Value, json};
use std::fs;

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
