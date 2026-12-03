use std::path::PathBuf;

use serde_json::Value;

use super::{Project, Running, git, success};

#[test]
fn inspection_reports_size_and_rejects_removal_of_busy_or_locked_checkout() {
    let project = Project::new("repository");
    let mut running = Running::start(&project, &project.root);
    let rows: Vec<Value> =
        serde_json::from_str(&project.warm(&["pool", "list", "--sizes", "--json"])).unwrap();

    assert!(rows[0]["job"].is_object());
    assert!(rows[0]["bytes"].as_u64().unwrap() > 0);
    assert!(project.failed(&["pool", "remove", "1"]).contains("in use"));

    running.finish();
    let rows = project.list();

    assert!(rows[0]["job"].is_null());
    assert_eq!(rows[0]["source"], serde_json::json!(project.root));

    let path = rows[0]["path"].as_str().unwrap();
    git(&project.root, &["worktree", "lock", path]);
    assert!(project.failed(&["pool", "remove", "1"]).contains("locked"));

    git(&project.root, &["worktree", "unlock", path]);
    project.warm(&["pool", "remove", "1"]);

    assert_eq!(project.list(), Vec::<Value>::new());
}

#[test]
fn retention_prunes_only_old_idle_checkouts() {
    let project = Project::new("repository");
    let ordinary = project.dir.path().canonicalize().unwrap().join("ordinary");

    git(
        &project.root,
        &["worktree", "add", "--detach", ordinary.to_str().unwrap()],
    );

    let mut running = Running::start(&project, &project.root);
    let idle = project.build();
    let preview = ["pool", "prune", "--keep", "0", "--dry-run"];

    assert_eq!(PathBuf::from(project.warm(&preview)), idle);
    assert_eq!(success(project.invoke(&idle, &preview)), "");

    git(&idle, &["switch", "-qc", "manual"]);
    assert_eq!(project.warm(&preview), "");

    git(&idle, &["switch", "--detach"]);
    running.finish();

    assert_eq!(
        project.warm(&[
            "pool",
            "prune",
            "--older-than",
            "1",
            "--keep",
            "1",
            "--dry-run"
        ]),
        ""
    );
    assert_eq!(
        PathBuf::from(project.warm(&["pool", "prune", "--keep", "1"])),
        idle
    );
    assert!(!idle.exists());
    assert!(ordinary.join(".git").exists());
    assert_eq!(project.list().len(), 1);
}
