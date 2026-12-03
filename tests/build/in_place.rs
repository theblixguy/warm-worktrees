use super::support::{Sample, git, success};
use std::{
    fs,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
#[test]
fn a_filesystem_without_reflinks_allows_in_place_builds_and_inspection() {
    let sample = Sample::in_directory(tempfile::tempdir_in("/dev/shm").unwrap(), &[]);
    let pooled = sample
        .cmd()
        .args(["run", "--", "echo", "started"])
        .output()
        .unwrap();
    assert!(!pooled.status.success());
    assert!(String::from_utf8_lossy(&pooled.stderr).contains("copy-on-write"));
    assert_eq!(pooled.stdout, b"");
    assert_eq!(sample.warm(&["pool", "list", "--json"]).trim(), "[]");
    assert_eq!(
        sample.warm(&["run", "--in-place", "--", "echo", "started"]),
        "started\n"
    );
    fs::write(
        sample.repo.join("warm.json5"),
        "{copyToNewCheckouts:['cache']}",
    )
    .unwrap();
    fs::create_dir(sample.repo.join("cache")).unwrap();
    let save = sample.cmd().args(["cache", "save"]).output().unwrap();
    assert!(!save.status.success());
    assert!(String::from_utf8_lossy(&save.stderr).contains("copy-on-write"));
}

#[cfg(target_os = "linux")]
#[test]
fn an_editing_checkout_requires_reflinks_only_when_it_clones_a_cache() {
    let sample = Sample::in_directory(
        tempfile::tempdir_in("/dev/shm").unwrap(),
        &[
            ("warm.json5", "{copyToNewCheckouts:['cache']}"),
            (".gitignore", "cache/"),
        ],
    );
    sample.warm(&["acquire", "-b", "without-cache"]);

    fs::create_dir(sample.repo.join("cache")).unwrap();
    fs::write(sample.repo.join("cache/item"), "saved").unwrap();
    let restore = sample
        .cmd()
        .args(["acquire", "-b", "with-cache"])
        .output()
        .unwrap();
    assert!(!restore.status.success());
    let error = String::from_utf8_lossy(&restore.stderr);
    assert!(error.contains("copy-on-write"), "{error}");
    let checkout = sample.warm(&["acquire", "with-cache"]);
    assert!(!Path::new(checkout.trim()).join("cache").exists());
}

#[test]
fn in_place_shares_configured_cache_across_worktrees_and_skips_preparation() {
    let sample = Sample::new(&[(
        "warm.json5",
        r#"{env:{CACHE:"${WARM_CACHE_DIR}/objects"},prepare:[{run:["false"],inputs:["input"],outputs:["prepared"]}]}"#,
    )]);
    let linked = sample.root.path().join("linked");

    git(
        &sample.repo,
        &[
            "worktree",
            "add",
            "-qb",
            "feature",
            linked.to_str().unwrap(),
        ],
    );

    let pkg = linked.join("pkg");
    fs::create_dir(&pkg).unwrap();
    fs::write(pkg.join("input"), "working edit").unwrap();
    success(
        sample
            .cmd()
            .env("GIT_DIR", sample.repo.join(".git"))
            .args(["run", "--in-place", "--from"])
            .arg(&pkg)
            .args([
                "--",
                "sh",
                "-ec",
                r#"mkdir -p "$CACHE"; cp input "$CACHE/input"; git branch --show-current >branch"#,
            ])
            .output()
            .unwrap(),
    );
    assert_eq!(fs::read_to_string(pkg.join("branch")).unwrap(), "feature\n");

    let cache = sample.warm(&["cache-path"]);
    assert_eq!(
        fs::read_to_string(Path::new(cache.trim()).join("objects/input")).unwrap(),
        "working edit"
    );
    assert_eq!(sample.warm(&["pool", "list", "--json"]).trim(), "[]");
}

#[test]
fn in_place_preserves_callers_git_index() {
    let sample = Sample::new(&[("input", "first")]);
    let index = sample.root.path().join("hook.index");
    let with_index = |args: &[&str]| {
        success(
            crate::support::git_environment::command("git")
                .args(args)
                .current_dir(&sample.repo)
                .env("GIT_INDEX_FILE", &index)
                .output()
                .unwrap(),
        )
    };
    with_index(&["read-tree", "HEAD"]);
    fs::write(sample.repo.join("input"), "staged").unwrap();
    with_index(&["add", "input"]);
    fs::write(sample.repo.join("input"), "working").unwrap();

    let output = success(
        sample
            .cmd()
            .env("GIT_INDEX_FILE", index)
            .args(["run", "--in-place", "--", "git", "show", ":input"])
            .output()
            .unwrap(),
    );

    assert_eq!(output, "staged");
    assert_eq!(git(&sample.repo, &["show", ":input"]), "first");
}

#[test]
fn watcher_sees_edits_and_receives_termination() {
    watcher(&[]);
}

#[test]
fn termination_reaches_a_watcher_launched_by_a_shell_script() {
    watcher(&["sh", "-c", r#""$@"; exit $?"#, "watcher"]);
}

fn watcher(shell: &[&str]) {
    let sample = Sample::new(&[("input", "original")]);
    let script = "trap 'cp input observed; exit 23' TERM; touch ready; while :; do sleep 0.1; done";
    let mut child = sample
        .cmd()
        .args(["run", "--in-place", "--"])
        .args(shell)
        .args(["sh", "-c", script])
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(8);
    while !sample.repo.join("ready").exists() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("watcher failed to start");
        }
        thread::sleep(Duration::from_millis(20));
    }

    fs::write(sample.repo.join("input"), "edited").unwrap();
    success(
        Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .output()
            .unwrap(),
    );

    let status = child.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);

    while !sample.repo.join("observed").is_file() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(
        fs::read_to_string(sample.repo.join("observed")).unwrap(),
        "edited"
    );

    if shell.is_empty() {
        assert_eq!(status.code(), Some(23));
    }
}
