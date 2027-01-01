use crate::support::{Sample, git, git_environment, success};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

#[test]
fn the_first_worktree_can_start_on_an_unborn_branch() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    git(root.path(), &["init", "-qb", "main", "source"]);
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
    let sample = Sample::new(&[
        ("warm.json5", "{copyToNewCheckouts:['cache/objects']}"),
        (".gitignore", "cache/\n.env\n"),
        ("src/unchanged", "original"),
        ("src/unstaged", "committed"),
        ("src/staged", "before"),
        ("src/removed", "present"),
    ]);
    let source = &sample.repo;
    let unchanged = source.join("src/unchanged");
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
    let sample = Sample::new(&[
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
    let sample = Sample::new(&[("file", "source")]);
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
