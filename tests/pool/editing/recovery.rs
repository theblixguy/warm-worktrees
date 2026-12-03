use std::fs;
use std::path::PathBuf;

use crate::{Project, git, success};

#[test]
fn moved_branch_requires_git_repair_before_acquire() {
    let project = Project::new("repository");
    let original = project.edit("topic");
    let moved = project.dir.path().canonicalize().unwrap().join("moved");
    fs::rename(&original, &moved).unwrap();
    let error = project.failed(&["acquire", "topic"]);
    assert!(error.contains("git worktree repair"), "{error}");

    git(&moved, &["worktree", "repair"]);
    assert_eq!(PathBuf::from(project.warm(&["acquire", "topic"])), moved);
}

#[test]
fn acquire_preserves_a_git_error_from_the_registered_checkout() {
    let project = Project::new("repository");
    let checkout = project.edit("topic");
    fs::write(checkout.join(".git"), "damaged worktree link").unwrap();
    let git = crate::git_environment::command("git")
        .current_dir(&checkout)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .unwrap();
    assert!(!git.status.success());
    let cause = String::from_utf8(git.stderr).unwrap();

    let error = project.failed(&["acquire", "topic"]);
    assert!(error.contains("topic"), "{error}");
    assert!(error.contains(checkout.to_str().unwrap()), "{error}");
    assert!(error.contains(cause.trim()), "{error}");
}

#[test]
fn prune_reports_an_unreadable_edit_record_and_removes_other_idle_worktrees() {
    let project = Project::new("repository");
    let blocked = project.edit("first");
    let idle = project.edit("second");
    project.warm(&["release", "first"]);
    project.warm(&["release", "second"]);
    let record = project.state("edit-1.json");
    fs::write(&record, "{").unwrap();

    let result = project.invoke(&project.root, &["prune"]);
    let warning = String::from_utf8_lossy(&result.stderr);
    assert!(warning.contains(blocked.to_str().unwrap()), "{warning}");
    assert!(warning.contains(record.to_str().unwrap()), "{warning}");
    assert_eq!(PathBuf::from(success(result)), idle);
    assert!(blocked.exists());
    assert!(!idle.exists());
}

#[test]
fn damaged_edit_record_leaves_other_released_worktrees_available() {
    let project = Project::new("repository");
    let first = project.edit("one");
    let second = project.edit("two");

    success(project.invoke(&first, &["release"]));
    success(project.invoke(&second, &["release"]));

    let record = project.root.join(".git/warm/edit-1.json");
    fs::write(&record, "{").unwrap();

    let acquisition = project.invoke(&project.root, &["acquire", "-b", "three"]);
    let warning = String::from_utf8_lossy(&acquisition.stderr);
    assert!(warning.contains(record.to_str().unwrap()), "{warning}");
    assert_eq!(PathBuf::from(success(acquisition)), second);
    assert!(
        project
            .warm(&["status"])
            .contains(&*record.to_string_lossy())
    );
    assert_eq!(fs::read_to_string(record).unwrap(), "{");
}
