use crate::support::{Sample, git, success};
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
