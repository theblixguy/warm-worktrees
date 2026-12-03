use std::fs;
use std::path::PathBuf;

use serde_json::Value;

use super::{Project, git};

#[test]
fn a_failed_build_clears_retained_products_before_the_next_build() {
    let project = Project::new("repository");
    project.configure("{poolSize: 1, retain: ['cache']}");
    project.warm(&[
        "run",
        "--",
        "sh",
        "-ec",
        "mkdir cache; echo old > cache/result",
    ]);

    let failed = project.invoke(
        &project.root,
        &[
            "run",
            "--",
            "sh",
            "-ec",
            "test -f cache/result; echo partial > cache/result; exit 42",
        ],
    );

    assert_eq!(failed.status.code(), Some(42));
    assert_eq!(
        project.warm(&[
            "run",
            "--",
            "sh",
            "-ec",
            "test ! -e cache/result; cat input"
        ]),
        "first"
    );
}

#[test]
fn pool_commands_report_numeric_ids_and_remove_in_numeric_order() {
    let project = Project::new("repository");
    project.warm(&["status"]);

    let state = project.root.join(".git/warm");
    for number in [10, 2] {
        fs::write(state.join(format!("build-{number}.owned")), "true").unwrap();
    }

    let list: Vec<Value> =
        serde_json::from_str(&project.warm(&["pool", "list", "--json"])).unwrap();
    assert_eq!(
        list.iter().map(|v| &v["id"]).collect::<Vec<_>>(),
        ["2", "10"]
    );
    assert!(
        !project
            .invoke(&project.root, &["pool", "remove", "build-2"])
            .status
            .success()
    );

    let preview = project.warm(&["pool", "remove", "--all", "--dry-run"]);
    assert_eq!(project.warm(&["pool", "remove", "--all", "--yes"]), preview);
    assert_eq!(project.warm(&["pool", "list", "--json"]), "[]");
}

#[test]
fn pruning_recovers_interrupted_checkout_creation() {
    let project = Project::new("repository");
    project.warm(&["status"]);

    let marker = project.state("build-1.owned");
    fs::write(&marker, "true").unwrap();

    let rows = project.list();
    let checkout = PathBuf::from(rows[0]["path"].as_str().unwrap());

    assert_eq!(rows[0]["state"], "idle");
    assert!(!checkout.exists());
    assert_eq!(
        PathBuf::from(project.warm(&["pool", "prune", "--keep", "1", "--dry-run"])),
        checkout
    );

    fs::create_dir_all(&checkout).unwrap();
    fs::write(checkout.join("kept"), "local work").unwrap();

    assert!(
        project
            .failed(&["pool", "remove", "1"])
            .contains("managed worktree")
    );
    assert!(marker.exists());
    assert_eq!(
        fs::read_to_string(checkout.join("kept")).unwrap(),
        "local work"
    );

    fs::remove_dir_all(&checkout).unwrap();
    project.warm(&["pool", "remove", "1"]);

    assert!(!marker.exists());
    assert_eq!(project.list(), Vec::<Value>::new());
}

#[test]
fn locked_and_attached_build_checkouts_are_preserved() {
    let project = Project::new("repository");
    let first = project.build();
    git(
        &first,
        &[
            "worktree",
            "lock",
            "--reason",
            "profiling",
            first.to_str().unwrap(),
        ],
    );

    let second = project.build();
    assert_ne!(first, second);

    git(&second, &["switch", "-qc", "working"]);
    let error = project.failed(&["run", "--pool-size", "2", "--no-wait", "--", "false"]);

    assert!(
        error.contains("profiling") && error.contains("working"),
        "{error}"
    );

    let third = project.build();
    assert_eq!(
        PathBuf::from(project.warm(&["pool", "remove", "--all", "--dry-run"])),
        third
    );

    project.warm(&["prune"]);
    assert!(first.exists() && second.exists() && !third.exists());
    assert_eq!(git(&second, &["branch", "--show-current"]), "working");
}

#[test]
fn missing_registered_checkout_keeps_its_marker() {
    let project = Project::new("repository");
    let first = project.build();
    git(&first, &["worktree", "lock", first.to_str().unwrap()]);
    let moved = first.with_extension("moved");
    fs::rename(&first, &moved).unwrap();
    assert!(
        project
            .failed(&["pool", "remove", "1"])
            .contains("locked managed worktree")
    );
    assert_eq!(
        project.warm(&["pool", "prune", "--keep", "0", "--dry-run"]),
        ""
    );
    assert!(project.state("build-1.owned").exists());

    fs::rename(&moved, &first).unwrap();
    git(&first, &["worktree", "unlock", first.to_str().unwrap()]);
    project.warm(&["pool", "remove", "1"]);

    assert!(!first.exists());
}

#[test]
fn a_build_checkout_cannot_start_a_nested_build() {
    let project = Project::new("repository");
    let checkout = project.build();
    let result = project.invoke(&checkout, &["run", "--", "true"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Cannot start a nested build"));
}

#[test]
fn status_validates_live_tickets_and_removes_abandoned_ones() {
    let project = Project::new("repository");
    project.warm(&["status"]);

    let path = project.state("queue-1-invalid.json");
    for cmd in [vec![], vec![""]] {
        let job = serde_json::json!({
            "pid": 1,
            "source": project.root,
            "command": cmd,
        });
        fs::write(&path, job.to_string()).unwrap();
        let file = fs::File::open(&path).unwrap();
        file.lock().unwrap();

        let error = project.failed(&["status", "--json"]);
        assert!(
            error.contains("queue-1-invalid.json") && error.contains("command"),
            "{error}"
        );

        drop(file);
        let status: Value = serde_json::from_str(&project.warm(&["status", "--json"])).unwrap();

        assert_eq!(status["queuedJobs"], serde_json::json!([]));
        assert!(!path.exists());
    }
}

#[test]
fn reservation_checks_next_ticket_only_after_predecessor_exits() {
    let project = Project::new("repository");
    project.warm(&["status"]);

    let first = project.state("queue-0-first.json");
    let second = project.state("queue-0-second.json");
    let job = serde_json::json!({
        "pid": 1,
        "source": project.root,
        "command": ["first"],
    });
    fs::write(&first, job.to_string()).unwrap();
    fs::write(&second, "{").unwrap();

    let first_owner = fs::File::open(&first).unwrap();
    let second_owner = fs::File::open(&second).unwrap();

    first_owner.lock().unwrap();
    second_owner.lock().unwrap();

    assert!(
        project
            .failed(&["run", "--no-wait", "--", "false"])
            .contains("No build checkout available")
    );

    drop(first_owner);
    assert!(
        project
            .failed(&["run", "--no-wait", "--", "false"])
            .contains("queue-0-second.json")
    );
    assert!(!first.exists());

    drop(second_owner);
    assert_eq!(project.warm(&["run", "--", "cat", "input"]), "first");
}

#[test]
fn a_damaged_machine_job_can_be_repaired() {
    let project = Project::new("repository");
    project.warm(&["doctor"]);

    let status = project.dir.path().join("home/permit-1.job");
    for damaged in [
        "{",
        r#"{"pid":42,"source":"/repo","command":["cargo"],"group":1}"#,
    ] {
        fs::write(&status, damaged).unwrap();
        assert!(
            project
                .failed(&["run", "--no-wait", "--", "true"])
                .contains("permit-1.job")
        );
    }

    fs::remove_file(&status).unwrap();
    assert_eq!(project.warm(&["run", "--", "cat", "input"]), "first");
}
