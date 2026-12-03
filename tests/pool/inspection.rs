use std::fs;
use std::path::PathBuf;

use serde_json::Value;

use super::{Project, git, success};

#[test]
fn doctor_identifies_branch_in_a_build_checkout() {
    let project = Project::new("repository");
    let first = project.build();
    let report: Value = serde_json::from_str(&project.warm(&["doctor", "--json"])).unwrap();

    assert_eq!(report["source"], serde_json::json!(project.root));
    assert!(report["freeBytes"].as_u64().unwrap() > 0);

    git(&first, &["switch", "-qc", "retained"]);
    assert!(
        project
            .failed(&["doctor"])
            .contains("Build checkout has a branch checked out")
    );
    assert_eq!(git(&first, &["branch", "--show-current"]), "retained");
}

#[test]
fn doctor_reads_json5_and_reports_invalid_limit() {
    let project = Project::new("repository");
    let home = project.dir.path().join("home");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("settings.json5"), "{maxConcurrent: 5,}").unwrap();

    let report: Value = serde_json::from_str(&project.warm(&["doctor", "--json"])).unwrap();
    assert_eq!(report["limit"], 5);

    fs::write(home.join("settings.json5"), "{maxConcurrent: 0}").unwrap();
    let result = project.invoke(&project.root, &["doctor"]);

    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("settings.json5"));
}

#[test]
fn doctor_identifies_old_checkouts_after_a_repository_move() {
    let project = Project::new("repository");
    let old = project.build();
    let edit = project.edit("topic");
    fs::write(edit.join("notes"), "keep").unwrap();
    let manual = old.parent().unwrap().join("build-78");

    git(
        &project.root,
        &["worktree", "add", "--detach", manual.to_str().unwrap()],
    );

    let moved = project.dir.path().canonicalize().unwrap().join("renamed");
    fs::rename(&project.root, &moved).unwrap();

    let history = moved.join(".git/warm/history");
    let unfinished = history.join("123-unfinished");
    fs::create_dir(&unfinished).unwrap();
    fs::write(
        unfinished.join("report.json"),
        serde_json::json!({ "checkout": manual }).to_string(),
    )
    .unwrap();

    let report = || -> Value {
        serde_json::from_str(&success(project.invoke(&moved, &["doctor", "--json"]))).unwrap()
    };
    let mut expected = vec![old.clone(), edit.clone()];
    expected.sort();

    let mut previous: Vec<PathBuf> =
        serde_json::from_value(report()["previousPoolWorktrees"].clone()).unwrap();
    previous.sort();
    assert_eq!(previous, expected);

    let current = PathBuf::from(success(
        project.invoke(&moved, &["run", "--raw", "--", "pwd"]),
    ));
    assert_ne!(old, current);

    git(
        &moved,
        &[
            "worktree",
            "lock",
            "--reason",
            "profiling",
            current.to_str().unwrap(),
        ],
    );

    let text = success(project.invoke(&moved, &["doctor"]));
    assert!(text.contains("git worktree repair") && text.contains("profiling"));

    git(&moved, &["worktree", "unlock", current.to_str().unwrap()]);
    success(project.invoke(&moved, &["pool", "prune", "--keep", "0"]));
    git(&moved, &["worktree", "repair"]);

    assert_eq!(fs::read_to_string(edit.join("notes")).unwrap(), "keep");
    assert!(manual.exists());
}

#[test]
fn unborn_branch_needs_an_initial_commit_to_build() {
    let project = Project::new("repository");
    git(&project.root, &["switch", "--orphan", "new"]);

    assert!(
        project
            .failed(&["run", "--", "true"])
            .contains("initial commit")
    );
    assert_eq!(project.list(), Vec::<Value>::new());

    git(
        &project.root,
        &["commit", "--allow-empty", "-qm", "initial"],
    );

    assert_eq!(project.warm(&["run", "--", "echo", "ready"]), "ready");
}

#[test]
fn a_checkout_timestamp_error_preserves_child_status_and_history() {
    let project = Project::new("repository");
    let marker = project.state("build-1.owned");
    let result = project.invoke(
        &project.root,
        &[
            "run",
            "--",
            "sh",
            "-c",
            r#"mv "$1" "$1.saved" && exit 41"#,
            "build",
            marker.to_str().unwrap(),
        ],
    );

    assert_eq!(result.status.code(), Some(41));
    assert!(String::from_utf8_lossy(&result.stderr).contains("build-1.owned"));

    let report: Value = serde_json::from_str(&project.warm(&["explain", "--json"])).unwrap();
    assert_eq!(report["exit"], 41);
}
