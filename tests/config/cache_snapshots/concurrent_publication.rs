use super::{
    Pending, archives, build, contents, editing, hold_manifest_read_lock, project,
    project_with_cache, publish, put, snapshot, state, wait_for,
};
use std::{
    fs::{self, File},
    process::Stdio,
};

#[test]
fn readers_can_use_previous_publication_while_a_writer_waits() {
    let repo = project_with_cache();
    publish(&repo, "previous");

    let guard = hold_manifest_read_lock(&repo);
    let mut next = Pending::build(&repo, "echo next > cache/result", &[]);
    wait_for(|| archives(&repo).contains("next\n"));
    assert_eq!(
        fs::read_to_string(editing(&repo, "before").join("cache/result")).unwrap(),
        "previous"
    );

    drop(guard);
    next.complete();

    assert_eq!(
        fs::read_to_string(editing(&repo, "after").join("cache/result")).unwrap(),
        "next\n"
    );
}

#[test]
fn two_checkouts_stage_independent_snapshots_while_readers_see_a_complete_pair() {
    let repo = project(r#"{ copyToNewCheckouts: ["objects", "products"], poolSize: 3 }"#);
    let command =
        r#"mkdir -p objects products; printf %s "$1" > objects/id; printf %s "$1" > products/id"#;
    build(&repo, &["sh", "-ec", command, "build", "original"]);
    let guard = hold_manifest_read_lock(&repo);
    let mut alpha = Pending::build(&repo, command, &["alpha"]);
    let mut beta = Pending::build(&repo, command, &["beta"]);

    wait_for(|| {
        let names = contents(&state(&repo).join("cache-snapshots"), "id");
        names.contains("alpha") && names.contains("beta")
    });

    let during = editing(&repo, "during");
    for path in ["objects/id", "products/id"] {
        assert_eq!(fs::read_to_string(during.join(path)).unwrap(), "original");
    }

    drop(guard);
    alpha.complete();
    beta.complete();

    let after = editing(&repo, "after");
    let first = fs::read_to_string(after.join("objects/id")).unwrap();

    assert!(["alpha", "beta"].contains(&first.as_str()));
    assert_eq!(
        fs::read_to_string(after.join("products/id")).unwrap(),
        first
    );
}

#[test]
fn publisher_waiting_on_a_prune_publishes_changed_and_unchanged_caches_together() {
    let repo = project(r#"{ copyToNewCheckouts: ["objects", "products"] }"#);
    for name in ["objects", "products"] {
        put(&repo.repo, &format!("{name}/id"), name);
    }

    snapshot(&repo);
    let reader = hold_manifest_read_lock(&repo);
    let mut prune = Pending(
        repo.cmd()
            .arg("prune")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );

    let writer = File::open(state(&repo).join("cache-writer.lock")).unwrap();
    wait_for(|| match writer.try_lock_shared() {
        Ok(()) => {
            writer.unlock().unwrap();
            false
        }
        Err(_) => true,
    });
    put(&repo.repo, "products/id", "updated");

    let mut publishing = Pending(repo.cmd().args(["cache", "save"]).spawn().unwrap());
    drop(reader);
    prune.complete();
    publishing.complete();
    for name in ["objects", "products"] {
        fs::remove_dir_all(repo.repo.join(name)).unwrap();
    }

    let edit = editing(&repo, "reader");
    assert_eq!(
        fs::read_to_string(edit.join("objects/id")).unwrap(),
        "objects"
    );
    assert_eq!(
        fs::read_to_string(edit.join("products/id")).unwrap(),
        "updated"
    );
}

#[test]
fn interrupted_publisher_keeps_its_private_copy_invisible_to_readers() {
    let repo = project_with_cache();
    publish(&repo, "complete");

    let reader = hold_manifest_read_lock(&repo);
    let mut publishing = Pending::build(&repo, "printf partial > cache/result", &[]);

    wait_for(|| archives(&repo).contains("partial"));
    publishing.0.kill().unwrap();
    publishing.0.wait().unwrap();
    drop(reader);

    assert_eq!(
        fs::read_to_string(editing(&repo, "recovered").join("cache/result")).unwrap(),
        "complete"
    );

    repo.warm(&["prune"]);
    assert!(!state(&repo).join("cache-snapshots").exists());
}
