mod recovery;

use std::fs;
use std::path::PathBuf;

use super::{Project, Running, git, success};

#[test]
fn active_bisect_blocks_release_with_newline_in_path() {
    let project = Project::new("two\nlines");
    let edit = project.edit("topic");
    git(&edit, &["bisect", "start"]);
    let result = project.invoke(&edit, &["release"]);

    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("BISECT_START"));

    git(&edit, &["bisect", "reset"]);
    success(project.invoke(&edit, &["release"]));

    assert_eq!(git(&edit, &["branch", "--show-current"]), "");
}

#[test]
fn release_keeps_retained_cache_and_clears_revision_outputs() {
    let project = Project::new("repository");
    project.configure("{retain: ['cache'], resetOnRevisionChange: ['out']}");

    let first = project.edit("feature");
    fs::create_dir(first.join("cache")).unwrap();
    fs::write(first.join("cache/artifact"), "compiled").unwrap();
    fs::write(first.join("input"), "pending").unwrap();
    assert!(!project.invoke(&first, &["release"]).status.success());

    git(&first, &["restore", "input"]);
    fs::write(first.join("secret"), "personal").unwrap();
    assert!(!project.invoke(&first, &["release"]).status.success());

    fs::remove_file(first.join("secret")).unwrap();
    fs::create_dir(first.join("out")).unwrap();
    fs::write(first.join("out/old"), "old").unwrap();
    success(project.invoke(&first, &["release"]));
    fs::write(project.root.join("input"), "second").unwrap();
    git(&project.root, &["commit", "-qam", "change"]);

    assert_eq!(project.edit("another"), first);
    assert_eq!(fs::read_to_string(first.join("input")).unwrap(), "second");
    assert_eq!(
        fs::read_to_string(first.join("cache/artifact")).unwrap(),
        "compiled"
    );
    assert!(!first.join("out").exists());
    assert_eq!(
        PathBuf::from(project.warm(&["acquire", "main"])),
        project.root
    );
}

#[test]
fn release_explains_how_to_keep_ignored_product() {
    let project = Project::new("repository");
    fs::write(project.root.join(".gitignore"), "cache/\n").unwrap();
    git(&project.root, &["add", ".gitignore"]);
    git(&project.root, &["commit", "-qm", "ignore cache"]);

    let edit = project.edit("feature");
    fs::create_dir(edit.join("cache")).unwrap();
    fs::write(edit.join("cache/compiled"), "data").unwrap();

    let error = project.failed(&["release", "feature"]);
    assert!(
        error.contains("add \"cache\" to retain in warm.json5"),
        "{error}"
    );

    fs::write(edit.join("warm.json5"), "{retain: ['cache']}").unwrap();
    git(&edit, &["add", "warm.json5"]);
    git(&edit, &["commit", "-qm", "retain cache"]);
    project.warm(&["release", "feature"]);

    assert_eq!(
        fs::read_to_string(edit.join("cache/compiled")).unwrap(),
        "data"
    );
}

#[test]
fn prune_previews_only_released_worktrees() {
    let project = Project::new("repository");
    let idle = project.edit("idle");
    let active = project.edit("active");

    success(project.invoke(&idle, &["release"]));
    assert_eq!(success(project.invoke(&idle, &["prune", "--dry-run"])), "");
    assert_eq!(PathBuf::from(project.warm(&["prune", "--dry-run"])), idle);
    assert!(idle.exists());

    project.warm(&["prune"]);
    assert!(active.exists());
    assert!(!idle.exists());
}

#[test]
fn released_worktree_with_new_work_survives_acquire_and_prune() {
    let project = Project::new("repository");
    let edit = project.edit("topic");
    success(project.invoke(&edit, &["release"]));
    fs::write(edit.join("notes"), "keep").unwrap();

    assert_ne!(project.edit("other"), edit);
    assert!(project.warm(&["status"]).contains("notes"));

    project.warm(&["prune"]);
    assert_eq!(fs::read_to_string(edit.join("notes")).unwrap(), "keep");
}

#[test]
fn a_busy_editing_checkout_can_be_released_after_its_build() {
    let project = Project::new("repository");
    let edit = project.edit("feature");
    let mut build = Running::start(&project, &edit);

    assert!(
        project
            .failed(&["release", "feature"])
            .contains("build is using")
    );

    build.finish();
    project.warm(&["release", "feature"]);
}

#[test]
fn index_flags_cannot_hide_edits_during_release_or_prune() {
    let project = Project::new("repository");
    let edit = project.edit("feature");
    git(&edit, &["update-index", "--assume-unchanged", "input"]);
    fs::write(edit.join("input"), "changed").unwrap();

    let result = project.invoke(&edit, &["release"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("hidden by Git index flags"));

    fs::write(edit.join("input"), "first").unwrap();
    success(project.invoke(&edit, &["release"]));
    git(&edit, &["update-index", "--no-assume-unchanged", "input"]);
    git(&edit, &["update-index", "--skip-worktree", "input"]);
    fs::write(edit.join("input"), "keep").unwrap();

    assert_ne!(project.edit("other"), edit);
    assert_eq!(project.warm(&["prune"]), "");
    assert_eq!(fs::read_to_string(edit.join("input")).unwrap(), "keep");
}

#[test]
fn sparse_and_clean_filtered_files_allow_release() {
    let project = Project::new("repository");
    for dir in ["app", "unused"] {
        fs::create_dir(project.root.join(dir)).unwrap();
        fs::write(project.root.join(dir).join("input.txt"), "line\r\n").unwrap();
    }

    fs::write(project.root.join(".gitattributes"), "*.txt text eol=crlf\n").unwrap();
    git(&project.root, &["add", "."]);
    git(&project.root, &["commit", "-qm", "directories"]);

    let edit = project.edit("sparse");
    git(&edit, &["sparse-checkout", "set", "--cone", "app"]);
    assert!(!edit.join("unused/input.txt").exists());

    git(
        &edit,
        &["update-index", "--assume-unchanged", "--", "app/input.txt"],
    );
    success(project.invoke(&edit, &["release"]));

    assert_eq!(PathBuf::from(project.warm(&["prune", "--dry-run"])), edit);
}
