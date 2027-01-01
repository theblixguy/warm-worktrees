use crate::support::{Sample, git, git_environment, success};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    time::{Duration, SystemTime},
};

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
fn checkout_uses_the_same_replacement_blob_as_git() {
    let sample = project(&[("file", "original"), ("other", "replacement")]);
    let repo = &sample.repo;
    git(repo, &["replace", "HEAD:file", "HEAD:other"]);
    git(repo, &["pack-refs", "--all"]);

    git(repo, &["worktree", "add", "../native", "HEAD"]);
    sample.warm(&["worktree", "add", "../edit", "HEAD"]);
    let root = sample.root.path();
    let expected = fs::read(root.join("native/file")).unwrap();
    assert_eq!(expected, b"replacement");
    assert_eq!(fs::read(root.join("edit/file")).unwrap(), expected);
}

#[cfg(target_os = "linux")]
#[test]
fn git_checks_out_a_source_file_on_another_filesystem() {
    let sample = project(&[("file", "committed")]);
    let source = tempfile::tempdir_in("/dev/shm").unwrap();
    // Keep .git on the checkout volume so Warm's reflink check succeeds.
    symlink(sample.repo.join(".git"), source.path().join(".git")).unwrap();
    fs::write(source.path().join("file"), "local edit").unwrap();

    let root = sample.root.path();
    git(&sample.repo, &["worktree", "add", "../native", "HEAD"]);
    success(
        sample
            .cmd()
            .current_dir(source.path())
            .args(["worktree", "add"])
            .arg(root.join("edit"))
            .arg("HEAD")
            .output()
            .unwrap(),
    );
    assert_eq!(
        fs::read(root.join("edit/file")).unwrap(),
        fs::read(root.join("native/file")).unwrap()
    );
}

#[test]
fn unstaged_attributes_cannot_change_checkout_bytes() {
    let sample = project(&[("src/.gitattributes", ""), ("src/file", "hello\n")]);
    fs::write(sample.repo.join("src/.gitattributes"), "file text\n").unwrap();
    fs::write(sample.repo.join("src/file"), "hello\r\n").unwrap();

    git(&sample.repo, &["worktree", "add", "../native", "HEAD"]);
    sample.warm(&["worktree", "add", "../edit", "HEAD"]);
    let root = sample.root.path();
    for name in ["src/.gitattributes", "src/file"] {
        assert_eq!(
            fs::read(root.join("edit").join(name)).unwrap(),
            fs::read(root.join("native").join(name)).unwrap(),
            "{name}"
        );
    }
}

#[test]
fn the_first_worktree_can_start_on_an_unborn_branch() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    git(root.path(), &["init", "-qb", "main", "source"]);
    git(&source, &["config", "core.useNanosec", "true"]);
    success(
        git_environment::command(env!("CARGO_BIN_EXE_warm"))
            .current_dir(source)
            .args(["worktree", "add", "../edit"])
            .output()
            .unwrap(),
    );
    let edit = root.path().join("edit");
    assert_eq!(
        git(&edit, &["status", "--porcelain=v2", "--branch"]),
        "# branch.oid (initial)\n# branch.head edit\n"
    );
}

#[test]
fn worktree_add_uses_the_requested_revision_and_only_the_selected_cache() {
    let sample = project(&[
        ("warm.json5", "{copyToNewCheckouts:['cache/objects']}"),
        (".gitignore", "cache/\n.env\n"),
        ("src/unchanged", "original"),
        ("src/unstaged", "committed"),
        ("src/staged", "before"),
        ("src/removed", "present"),
    ]);
    let source = &sample.repo;
    let unchanged = source.join("src/unchanged");
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs::File::open(&unchanged)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    fs::write(source.join("src/unstaged"), "unrelated").unwrap();
    fs::write(source.join("src/staged"), "after").unwrap();
    git(source, &["add", "src/staged"]);
    fs::remove_file(source.join("src/removed")).unwrap();
    fs::write(source.join(".env"), "secret").unwrap();
    fs::write(source.join("scratch"), "untracked").unwrap();
    fs::create_dir_all(source.join("cache/objects")).unwrap();
    fs::write(source.join("cache/objects/file"), "built").unwrap();
    fs::write(source.join("cache/local"), "private").unwrap();
    let before = git(source, &["status", "--porcelain"]);

    sample.warm(&["worktree", "add", "-b", "feature", "../new tree", "HEAD"]);
    let target = sample.root.path().join("new tree");
    assert_eq!(
        git(&target, &["branch", "--show-current"]).trim(),
        "feature"
    );
    assert_eq!(git(&target, &["status", "--porcelain"]), "");
    assert_eq!(
        fs::metadata(target.join("src/unchanged"))
            .unwrap()
            .modified()
            .unwrap(),
        modified
    );
    assert_eq!(
        fs::read_to_string(target.join("cache/objects/file")).unwrap(),
        "built"
    );
    for path in [".env", "scratch", "cache/local"] {
        assert!(!target.join(path).try_exists().unwrap(), "{path}");
    }

    fs::write(target.join("cache/objects/file"), "rebuilt").unwrap();
    fs::write(target.join("src/unchanged"), "edit").unwrap();
    assert_eq!(
        fs::read_to_string(source.join("cache/objects/file")).unwrap(),
        "built"
    );
    assert_eq!(fs::read_to_string(unchanged).unwrap(), "original");
    assert_eq!(git(source, &["status", "--porcelain"]), before);
}

#[test]
fn switching_revisions_respects_changed_paths_and_cache_rules() {
    let sample = project(&[
        ("warm.json5", "{}"),
        ("dir", "older"),
        ("deleted", "older"),
        (".gitignore", "cache/"),
    ]);
    let source = &sample.repo;
    git(source, &["branch", "older"]);
    fs::remove_file(source.join("dir")).unwrap();
    fs::create_dir(source.join("dir")).unwrap();
    fs::write(source.join("dir/file"), "newer").unwrap();
    fs::remove_file(source.join("deleted")).unwrap();
    fs::write(source.join("warm.json5"), "{copyToNewCheckouts:['cache']}").unwrap();
    git(source, &["add", "."]);
    git(
        source,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "change paths",
        ],
    );
    fs::create_dir(source.join("cache")).unwrap();
    fs::write(source.join("cache/file"), "private").unwrap();

    sample.warm(&["worktree", "add", "../second", "older"]);
    let target = sample.root.path().join("second");
    assert_eq!(git(&target, &["status", "--porcelain"]), "");
    assert_eq!(fs::read_to_string(target.join("dir")).unwrap(), "older");
    assert!(target.join("deleted").is_file());
    assert!(!target.join("cache").try_exists().unwrap());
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

#[test]
fn worktree_add_applies_the_target_revisions_line_endings() {
    let sample = project(&[
        (".gitattributes", "*.txt text eol=lf\n"),
        ("a.txt", "one\n"),
    ]);
    let source = &sample.repo;
    git(source, &["switch", "-qc", "windows"]);
    fs::write(source.join(".gitattributes"), "*.txt text eol=crlf\n").unwrap();
    git(
        source,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qam",
            "change line endings",
        ],
    );
    git(source, &["switch", "-q", "main"]);
    sample.warm(&["worktree", "add", "../second", "windows"]);
    let target = sample.root.path().join("second");
    assert_eq!(fs::read(target.join("a.txt")).unwrap(), b"one\r\n");
    assert_eq!(fs::read(source.join("a.txt")).unwrap(), b"one\n");
}

#[test]
fn checkout_handles_literal_paths_and_target_attributes_in_large_directories() {
    let sample = project(&[(".gitattributes", "*.txt text eol=crlf\n")]);
    let dir = sample.repo.join("src");
    fs::create_dir(&dir).unwrap();
    for n in 0..160 {
        fs::write(dir.join(format!("file {n}")), n.to_string()).unwrap();
    }
    let special = "src/line\nbreak\t[1].txt";
    fs::write(sample.repo.join(special), "one\n").unwrap();
    git(&sample.repo, &["add", "src"]);
    git(
        &sample.repo,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "add files"],
    );
    fs::write(dir.join("file 73"), "99").unwrap();

    sample.warm(&["worktree", "add", "../other"]);
    let checkout = sample.root.path().join("other");
    assert_eq!(fs::read(checkout.join(special)).unwrap(), b"one\r\n");
    assert_eq!(fs::read(checkout.join("src/file 73")).unwrap(), b"73");
    assert_eq!(git(&checkout, &["status", "--porcelain"]), "");
}

fn project(files: &[(&str, &str)]) -> Sample {
    let root = tempfile::tempdir().unwrap();
    #[cfg(target_os = "macos")]
    success(
        std::process::Command::new("chmod")
            .arg("-N")
            .arg(root.path())
            .output()
            .unwrap(),
    );
    #[cfg(target_os = "linux")]
    {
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
