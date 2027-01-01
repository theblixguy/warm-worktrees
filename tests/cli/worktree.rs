mod attributes;
mod checkout;
mod hooks;
mod index;
mod permissions;

use crate::support::{Sample, git};
use std::fs;

#[test]
fn worktree_add_rejects_unsafe_settings_before_creating_a_branch() {
    for (key, value) in [
        ("core.useNanosec", None),
        ("core.useNanosec", Some("false")),
        ("core.trustctime", Some("false")),
        ("core.checkStat", Some("minimal")),
    ] {
        let sample = Sample::new(&[("file", "clean")]);
        if let Some(value) = value {
            git(&sample.repo, &["config", "core.useNanosec", "true"]);
            git(&sample.repo, &["config", key, value]);
        }
        let before = git(&sample.repo, &["worktree", "list", "--porcelain"]);
        assert_rejected(&sample, key);
        assert_eq!(
            git(&sample.repo, &["worktree", "list", "--porcelain"]),
            before
        );
        assert_eq!(git(&sample.repo, &["branch", "--list", "feature"]), "");
        assert!(!sample.root.path().join("edit").exists());
    }
}

#[test]
fn worktree_add_checks_branch_specific_settings_before_cloning_files() {
    let sample = project(&[("file", "clean")]);
    fs::write(
        sample.repo.join(".git/feature.config"),
        "[core]\nuseNanosec = false\n",
    )
    .unwrap();
    git(
        &sample.repo,
        &[
            "config",
            "includeIf.onbranch:feature.path",
            "feature.config",
        ],
    );
    assert_rejected(&sample, "core.useNanosec");
    assert!(!sample.root.path().join("edit/file").exists());
}

fn project(files: &[(&str, &str)]) -> Sample {
    let root = tempfile::tempdir().unwrap();
    #[cfg(target_os = "macos")]
    crate::support::success(
        std::process::Command::new("chmod")
            .arg("-N")
            .arg(root.path())
            .output()
            .unwrap(),
    );
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let acl = "system.posix_acl_default";
        if xattr::list(root.path()).unwrap().any(|name| name == acl) {
            xattr::remove(root.path(), acl).unwrap();
        }
    }
    let sample = Sample::in_directory(root, files);
    git(&sample.repo, &["config", "core.useNanosec", "true"]);
    sample
}

fn assert_rejected(sample: &Sample, reason: &str) {
    let output = sample
        .cmd()
        .args(["worktree", "add", "-b", "feature", "../edit"])
        .output()
        .unwrap();
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "accepted {reason}");
    assert!(message.contains(reason), "{message}");
}
