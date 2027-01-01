use super::project;
use crate::support::{git, git_environment, success};
use std::fs;
use std::time::{Duration, SystemTime};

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
    std::os::unix::fs::symlink(sample.repo.join(".git"), source.path().join(".git")).unwrap();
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
