use crate::support::{Sample, git, git_environment, success};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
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

#[test]
fn inherited_checkout_permissions_match_git() {
    let sample = project(&[("file", "committed")]);
    let root = sample.root.path();
    #[cfg(target_os = "linux")]
    let group = {
        use rustix::process::{getegid, getgroups};

        fs::File::open(sample.repo.join("file"))
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
        let primary = getegid();
        getgroups().unwrap().into_iter().find(|&gid| gid != primary)
    };
    for name in ["native", "edit"] {
        let dir = root.join(name);
        fs::create_dir(&dir).unwrap();
        #[cfg(target_os = "linux")]
        {
            if let Some(gid) = group {
                std::os::unix::fs::chown(&dir, None, Some(gid.as_raw())).unwrap();
            }
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o2755)).unwrap();
        }
        #[cfg(target_os = "macos")]
        success(
            std::process::Command::new("chmod")
                .args([
                    "+a",
                    "everyone allow readattr,file_inherit,directory_inherit",
                ])
                .arg(&dir)
                .output()
                .unwrap(),
        );
    }

    git(&sample.repo, &["worktree", "add", "../native", "HEAD"]);
    sample.warm(&["worktree", "add", "../edit", "HEAD"]);
    let native = root.join("native/file");
    let edit = root.join("edit/file");
    assert_eq!(fs::read(&edit).unwrap(), fs::read(&native).unwrap());
    let expected = fs::metadata(&native).unwrap();
    let actual = fs::metadata(&edit).unwrap();
    #[cfg(target_os = "linux")]
    if let Some(gid) = group {
        assert_eq!(expected.gid(), gid.as_raw());
    } else {
        // A clone would pass the group check here but keep the source mtime.
        assert_ne!(actual.modified().unwrap(), SystemTime::UNIX_EPOCH);
    }
    assert_eq!(actual.gid(), expected.gid());
    assert_eq!(actual.mode(), expected.mode());
    #[cfg(target_os = "macos")]
    {
        let acl = |path| {
            let listing = success(
                std::process::Command::new("ls")
                    .arg("-le")
                    .arg(path)
                    .output()
                    .unwrap(),
            );
            listing.lines().skip(1).collect::<String>()
        };
        let inherited = acl(native);
        assert!(inherited.contains("inherited"), "{inherited}");
        assert_eq!(acl(edit), inherited);
    }
}

#[test]
fn tracked_files_use_git_permissions_and_leave_source_attributes_behind() {
    let sample = project(&[("plain", "text"), ("tool", "executable"), ("local", "data")]);
    let source = &sample.repo;
    fs::set_permissions(source.join("tool"), fs::Permissions::from_mode(0o755)).unwrap();
    git(source, &["add", "tool"]);
    git(
        source,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "make executable",
        ],
    );
    xattr::set(source.join("local"), "user.warm-test", b"private").unwrap();
    let root = sample.root.path();
    for (program, path) in [("git", "native"), (env!("CARGO_BIN_EXE_warm"), "edit")] {
        fs::create_dir(root.join(path)).unwrap();
        success(
            git_environment::command("sh")
                .current_dir(source)
                .args([
                    "-c",
                    r#"umask 077; exec "$@""#,
                    "sh",
                    program,
                    "worktree",
                    "add",
                    &format!("../{path}"),
                    "HEAD",
                ])
                .output()
                .unwrap(),
        );
    }
    for name in ["plain", "tool", "local"] {
        let native = root.join("native").join(name);
        let edit = root.join("edit").join(name);
        assert_eq!(
            fs::metadata(&edit).unwrap().mode(),
            fs::metadata(&native).unwrap().mode(),
            "{name}"
        );
        assert_eq!(fs::read(&edit).unwrap(), fs::read(native).unwrap());
        assert_eq!(xattr::get(&edit, "user.warm-test").unwrap(), None);
    }
    assert_eq!(
        xattr::get(source.join("local"), "user.warm-test")
            .unwrap()
            .unwrap(),
        b"private"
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
fn conditional_line_endings_match_a_native_checkout_of_the_same_branch() {
    let sample = project(&[("file", "one\ntwo\n")]);
    let source = &sample.repo;
    fs::write(
        source.join(".git/windows.config"),
        "[core]\nautocrlf = true\n",
    )
    .unwrap();
    git(
        source,
        &[
            "config",
            "includeIf.onbranch:windows.path",
            "windows.config",
        ],
    );
    git(source, &["branch", "windows"]);
    git(source, &["worktree", "add", "../native", "windows"]);
    let expected = fs::read(sample.root.path().join("native/file")).unwrap();
    assert_eq!(expected, b"one\r\ntwo\r\n");
    git(source, &["worktree", "remove", "../native"]);
    sample.warm(&["worktree", "add", "../edit", "windows"]);
    assert_eq!(
        fs::read(sample.root.path().join("edit/file")).unwrap(),
        expected
    );
}

#[test]
fn checkout_accepts_non_utf8_index_paths_and_attribute_values() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let sample = project(&[("file", "hello\n")]);
    let source = &sample.repo;
    fs::write(
        source.join(".gitattributes"),
        b"file text eol=crlf custom=\xff\n",
    )
    .unwrap();
    git(source, &["add", ".gitattributes"]);
    git(
        source,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "set attributes",
        ],
    );
    let raw_name = OsStr::from_bytes(b"invalid-\xff");
    let blob = git(source, &["rev-parse", "HEAD:file"]);
    success(
        git_environment::command("git")
            .current_dir(source)
            .args([
                "update-index",
                "--add",
                "--cacheinfo",
                "100644",
                blob.trim(),
            ])
            .arg(raw_name)
            .output()
            .unwrap(),
    );
    #[cfg(target_os = "linux")]
    git(
        source,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "add raw path",
        ],
    );
    sample.warm(&["worktree", "add", "../edit"]);
    let target = sample.root.path().join("edit");
    #[cfg(target_os = "linux")]
    assert_eq!(fs::read(target.join(raw_name)).unwrap(), b"hello\n");
    assert_eq!(fs::read(target.join("file")).unwrap(), b"hello\r\n");
    assert_eq!(git(&target, &["status", "--porcelain"]), "");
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

fn write_index_hook(directory: &std::path::Path, script: &str) {
    fs::create_dir_all(directory).unwrap();
    let hook = directory.join("post-index-change");
    fs::write(&hook, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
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
