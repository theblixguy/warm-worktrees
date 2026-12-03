use std::fs;
use std::path::PathBuf;

use super::{Project, Running, git, success};

#[test]
fn free_space_cleanup_skips_busy_and_git_locked_checkouts() {
    let project = Project::new("repository");
    let _running = Running::start(&project, &project.root);
    let idle = project.build();
    let preview = ["pool", "prune", "--min-free-gib", "8000000", "--dry-run"];

    assert_eq!(
        project.warm(&["pool", "prune", "--min-free-gib", "0.001"]),
        ""
    );

    git(&project.root, &["worktree", "lock", idle.to_str().unwrap()]);
    assert_eq!(project.warm(&preview), "");

    git(
        &project.root,
        &["worktree", "unlock", idle.to_str().unwrap()],
    );

    assert_eq!(PathBuf::from(project.warm(&preview)), idle);
    assert!(idle.exists());

    project.warm(&["pool", "prune", "--min-free-gib", "8000000"]);
    assert!(!idle.exists());
}

#[test]
fn machine_free_space_setting_reclaims_checkout_data_and_preserves_cache() {
    let project = Project::new("repository");
    project.configure("{retain: ['cache']}");
    project.warm(&[
        "run",
        "--",
        "sh",
        "-ec",
        "mkdir -p cache && touch cache/marker",
    ]);

    let shared = PathBuf::from(project.warm(&["cache-path"]));
    fs::write(shared.join("keep"), "compiler cache").unwrap();
    fs::write(
        project.dir.path().join("home/settings.json5"),
        "{minFreeGiB: 8000000}",
    )
    .unwrap();

    let result = project.invoke(
        &project.root,
        &[
            "run",
            "--raw",
            "--",
            "sh",
            "-ec",
            "test ! -f cache/marker && echo rebuilt",
        ],
    );

    assert!(String::from_utf8_lossy(&result.stderr).contains("short of the free-space target"));
    assert_eq!(success(result), "rebuilt");
    assert!(shared.join("keep").exists());
}

#[test]
fn no_wait_preserves_checkout_while_a_cache_writer_holds_the_lock() {
    let project = Project::new("repository");
    project.configure("{copyToNewCheckouts: ['cache']}");

    let checkout = PathBuf::from(project.warm(&[
        "run",
        "--raw",
        "--",
        "sh",
        "-ec",
        "mkdir -p cache && echo cached > cache/product && pwd",
    ]));

    fs::write(
        project.dir.path().join("home/settings.json5"),
        "{minFreeGiB: 8000000}",
    )
    .unwrap();

    let lock = fs::File::open(project.state("cache-writer.lock")).unwrap();
    lock.lock().unwrap();

    let error = project.failed(&["run", "--no-wait", "--", "true"]);
    assert!(error.contains("Timed out waiting") && error.contains("cache-writer.lock"));
    assert_eq!(
        fs::read_to_string(checkout.join("cache/product")).unwrap(),
        "cached\n"
    );
}

#[test]
fn doctor_reports_an_inaccessible_pool_before_reporting_available_space() {
    let project = Project::new("repository");
    let pool_parent = project.dir.path().join(".warm");
    std::os::unix::fs::symlink(".warm", &pool_parent).expect("set up a broken pool path");

    let error = project.failed(&["doctor", "--json"]);
    assert!(error.contains(".warm"), "missing pool path in {error}");
}
