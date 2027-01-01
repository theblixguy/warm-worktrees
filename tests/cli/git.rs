use crate::support::{Sample, git, git_environment, success};
use std::{ffi::OsStr, fs, os::unix::ffi::OsStrExt};

#[test]
fn git_can_clone_outside_a_repository_and_use_global_options() {
    let sample = Sample::new(&[("file", "committed")]);
    let root = sample.root.path();
    success(
        sample
            .cmd()
            .current_dir(root)
            .args(["clone", "--", "source", "-local copy"])
            .output()
            .unwrap(),
    );
    assert_eq!(
        fs::read(root.join("-local copy/file")).unwrap(),
        b"committed"
    );
    let revision = success(
        sample
            .cmd()
            .current_dir(root)
            .args(["git", "-C", "-local copy", "rev-parse", "HEAD"])
            .output()
            .unwrap(),
    );
    assert_eq!(revision, git(&sample.repo, &["rev-parse", "HEAD"]));
}

#[test]
fn native_worktree_commands_bypass_warm_configuration_and_keep_git_errors() {
    let sample = Sample::new(&[("warm.json5", "invalid configuration")]);
    git(&sample.repo, &["worktree", "add", "../old", "HEAD"]);
    sample.warm(&["worktree", "move", "../old", "../new tree"]);
    let list = ["worktree", "list", "--porcelain", "-z"];
    assert_eq!(sample.warm(&list), git(&sample.repo, &list));
    sample.warm(&["worktree", "remove", "--", "../new tree"]);
    assert!(!sample.root.path().join("new tree").exists());

    let missing = ["worktree", "remove", "../new tree"];
    let expected = git_environment::command("git")
        .current_dir(&sample.repo)
        .args(missing)
        .output()
        .unwrap();
    let result = sample.cmd().args(missing).output().unwrap();
    assert!(!expected.status.success());
    assert_eq!(result, expected);
}

#[test]
fn git_receives_literal_arguments_and_the_callers_environment() {
    let sample = Sample::new(&[]);
    let output = sample
        .cmd()
        .env("GIT_INDEX_FILE", "alternate index")
        .args([
            "git",
            "-c",
            r#"alias.inspect=!printf '%s\n' "$GIT_INDEX_FILE" "$@"; exit 37 #"#,
            "inspect",
            "--",
            "--help",
            "a *",
            "",
        ])
        .arg(OsStr::from_bytes(b"raw-\xff"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(37), "{output:?}");
    assert_eq!(
        output.stdout,
        b"alternate index\n--\n--help\na *\n\nraw-\xff\n"
    );
}

#[test]
fn unsupported_add_flags_cannot_silently_bypass_warm() {
    let sample = Sample::new(&[]);
    let failed = sample
        .cmd()
        .args(["worktree", "add", "--detach", "../edit"])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(!sample.root.path().join("edit").exists());
}
