use super::project;
use crate::support::{git, success};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

#[test]
fn index_hooks_see_the_same_checkout_as_git() {
    let sample = project(&[("file", "public"), ("other", "clean")]);
    fs::write(sample.repo.join("file"), "private").unwrap();
    write_index_hook(
        &sample.repo.join(".git/hooks"),
        "echo \"$1 $2\" >> observed\ncat file other >> observed",
    );
    git(&sample.repo, &["worktree", "add", "../native", "HEAD"]);
    sample.warm(&["worktree", "add", "../edit", "HEAD"]);
    let root = sample.root.path();
    let expected = fs::read_to_string(root.join("native/observed")).unwrap();
    assert!(expected.contains("publicclean"), "{expected}");
    assert_eq!(
        fs::read_to_string(root.join("edit/observed")).unwrap(),
        expected
    );
}

#[test]
fn a_branch_specific_index_hook_runs_after_checkout() {
    let sample = project(&[("file", "committed")]);
    fs::write(
        sample.repo.join(".git/feature.config"),
        "[core]\n hooksPath = ../hooks\n",
    )
    .unwrap();
    write_index_hook(
        &sample.root.path().join("hooks"),
        "if test \"$1\" = 1; then cat file > generated; fi",
    );
    git(
        &sample.repo,
        &[
            "config",
            "includeIf.onbranch:feature.path",
            "feature.config",
        ],
    );
    sample.warm(&["worktree", "add", "-b", "feature", "../edit"]);
    assert_eq!(
        fs::read(sample.root.path().join("edit/generated")).unwrap(),
        b"committed"
    );
}

#[test]
fn a_tracked_index_hook_sees_the_completed_checkout() {
    let sample = project(&[("file", "public"), ("other", "clean")]);
    let source = &sample.repo;
    write_index_hook(
        &source.join(".hooks"),
        "if test \"$1\" = 1; then cat file > generated; fi",
    );
    git(source, &["add", ".hooks"]);
    git(source, &["commit", "-qm", "track hook"]);
    git(source, &["config", "core.hooksPath", ".hooks"]);
    fs::write(source.join("file"), "private").unwrap();
    sample.warm(&["worktree", "add", "../edit"]);
    assert_eq!(
        fs::read(sample.root.path().join("edit/generated")).unwrap(),
        b"public"
    );
}

#[test]
fn configured_checkout_hooks_can_fail_and_report_diagnostics() {
    let sample = project(&[("file", "checked out")]);
    git(
        &sample.repo,
        &["config", "hook.verify.event", "post-checkout"],
    );
    git(
        &sample.repo,
        &[
            "config",
            "hook.verify.command",
            "cat file >> ran; echo rejected >&2; false",
        ],
    );
    let result = sample
        .cmd()
        .args(["worktree", "add", "../edit"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("rejected"));
    assert_eq!(
        fs::read_to_string(sample.root.path().join("edit/ran")).unwrap(),
        "checked out"
    );
}

#[test]
fn worktree_add_runs_the_git_hook_once_and_leaves_an_occupied_path_alone() {
    let sample = project(&[("file", "source")]);
    let hook = sample.repo.join(".git/hooks/post-checkout");
    fs::write(
        &hook,
        "#!/bin/sh\ncat file >> hook-result\necho applied >&2\n",
    )
    .unwrap();
    fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
    let target = sample.root.path().join("other");
    let result = sample
        .cmd()
        .args(["worktree", "add", "../other"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&result.stderr).contains("applied"));
    success(result);
    assert_eq!(
        fs::read_to_string(target.join("hook-result")).unwrap(),
        "source"
    );
    symlink(&target, sample.root.path().join("alias")).unwrap();
    let failed = sample
        .cmd()
        .args(["worktree", "add", "-b", "retry", "../alias"])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert_eq!(
        fs::read_to_string(target.join("hook-result")).unwrap(),
        "source"
    );
    assert_eq!(git(&sample.repo, &["branch", "--list", "retry"]), "");
}

fn write_index_hook(directory: &std::path::Path, script: &str) {
    fs::create_dir_all(directory).unwrap();
    let hook = directory.join("post-index-change");
    fs::write(&hook, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
}
