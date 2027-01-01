use super::project;
use crate::support::{Sample, git};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, SystemTime};

#[test]
fn git_detects_a_same_size_edit_that_preserves_the_cloned_files_mtime() {
    let sample = project(&[("file", "clean"), ("nano", "clean")]);
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    for name in ["file", "nano"] {
        fs::File::open(sample.repo.join(name))
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    sample.warm(&["worktree", "add", "../edit"]);
    let checkout = sample.root.path().join("edit");
    let file = checkout.join("file");
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), old);
    fs::write(&file, "dirty").unwrap();
    fs::File::open(&file).unwrap().set_modified(old).unwrap();
    assert_eq!(git(&checkout, &["status", "--porcelain"]), " M file\n");
    git(&checkout, &["add", "-u"]);
    assert_eq!(git(&checkout, &["show", ":file"]), "dirty");

    let nano = checkout.join("nano");
    assert_eq!(fs::metadata(&nano).unwrap().modified().unwrap(), old);
    fs::write(&nano, "dirty").unwrap();
    fs::File::open(&nano)
        .unwrap()
        .set_modified(old + Duration::from_nanos(1))
        .unwrap();
    // Git could detect the edit from ctime alone even if it ignored nanoseconds.
    let changes = git(
        &checkout,
        &["-c", "core.trustctime=false", "diff-files", "--name-only"],
    );
    assert_eq!(changes, "nano\n");
}

#[test]
fn interrupted_verification_cannot_leave_private_edits_for_git_add() {
    use std::os::unix::process::ExitStatusExt;

    let sample = project(&[("file", "public")]);
    fs::write(sample.repo.join("file"), "private").unwrap();
    let result = interrupt_checkout(&sample, "hash-object", r#"kill -TERM "$PPID"; exit 1"#);
    assert_eq!(
        result.status.signal(),
        Some(rustix::process::Signal::TERM.as_raw()),
        "{result:?}"
    );

    let checkout = sample.root.path().join("edit");
    git(&checkout, &["add", "-A"]);
    let staged = git(&checkout, &["diff", "--cached", "HEAD"]);
    assert!(!staged.contains("private"), "{staged}");
}

#[test]
fn checkout_preserves_an_edit_made_after_index_refresh() {
    let sample = project(&[("file", "clean")]);
    interrupt_checkout(&sample, "checkout-index", "echo changed > file");
    assert_eq!(
        fs::read(sample.root.path().join("edit/file")).unwrap(),
        b"changed\n"
    );
}

#[test]
fn refresh_reports_the_conflicting_path() {
    let sample = project(&[("file", "clean")]);
    let result = interrupt_checkout(&sample, "update-index", "echo conflict > file");
    let message = String::from_utf8_lossy(&result.stderr);
    assert!(message.contains("file:"), "{message}");
}

#[test]
fn ignore_stat_matches_git_for_both_cloned_and_checked_out_files() {
    let sample = project(&[("file", "public"), ("other", "clean")]);
    fs::write(sample.repo.join("file"), "private").unwrap();
    git(&sample.repo, &["config", "core.ignoreStat", "true"]);
    git(&sample.repo, &["worktree", "add", "../native", "HEAD"]);
    sample.warm(&["worktree", "add", "../edit", "HEAD"]);

    let root = sample.root.path();
    let flags = ["ls-files", "-v"];
    assert_eq!(
        git(&root.join("edit"), &flags),
        git(&root.join("native"), &flags)
    );
}

#[test]
fn a_locked_index_reports_the_failure_and_leaves_no_private_edits() {
    let sample = project(&[("file", "public"), ("other", "clean")]);
    fs::write(sample.repo.join("file"), "private").unwrap();
    let result = interrupt_checkout(
        &sample,
        "update-index",
        r#"touch "$(git rev-parse --git-path index).lock""#,
    );
    let message = String::from_utf8_lossy(&result.stderr);
    let file = sample.root.path().join("edit/file");
    if file.try_exists().unwrap() {
        assert_eq!(fs::read(file).unwrap(), b"public");
    }
    assert!(message.contains("index.lock"), "{message}");
    assert!(
        message.contains("update-index") && message.contains("exit status"),
        "{message}"
    );
}

fn interrupt_checkout(sample: &Sample, command: &str, action: &str) -> std::process::Output {
    use std::{env, iter};

    let root = sample.root.path();
    let wrapper = root.join("git");
    fs::write(
        &wrapper,
        format!(
            r#"#!/bin/sh
set -e
export PATH="$ORIGINAL_PATH"
for arg do
    if [ "$arg" = {command} ]; then
        cd ../edit
        {action}
        cd - >/dev/null
        break
    fi
done
exec git "$@"
"#
        ),
    )
    .unwrap();
    fs::set_permissions(wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let original = env::var_os("PATH").unwrap();
    let path =
        env::join_paths(iter::once(root.to_owned()).chain(env::split_paths(&original))).unwrap();
    let result = sample
        .cmd()
        .env("ORIGINAL_PATH", original)
        .env("PATH", path)
        .args(["worktree", "add", "../edit"])
        .output()
        .unwrap();
    assert!(!result.status.success(), "{result:?}");
    result
}
