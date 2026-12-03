use super::{
    Sample, archives, build, cache, checkout, editing, lock_checkout, project, project_with_cache,
    publish, put, snapshot, unlock,
};
use std::{collections::BTreeSet, fs, path::Path};

#[test]
fn removed_checkout_reclaims_superseded_archives() {
    retired_checkout_keeps_latest(|repo, path| {
        let name = path
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .strip_prefix("build-")
            .unwrap();
        repo.warm(&["pool", "remove", name]);
    });
}

#[test]
fn failed_checkout_reclaims_superseded_archives() {
    retired_checkout_keeps_latest(|repo, _| {
        let result = repo
            .cmd()
            .args([
                "run",
                "--",
                "sh",
                "-ec",
                "echo unfinished > cache/result; exit 23",
            ])
            .output()
            .unwrap();

        assert_eq!(result.status.code(), Some(23));
    });
}

#[test]
fn last_snapshot_survives_removal_until_a_local_build_replaces_it() {
    let repo = project_with_cache();
    let first = publish(&repo, "from-checkout");
    let number = first
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix("build-")
        .unwrap();
    repo.warm(&["pool", "remove", number]);
    assert_eq!(
        fs::read_to_string(editing(&repo, "after-removal").join("cache/result")).unwrap(),
        "from-checkout"
    );

    put(&cache(&repo), "result", "local");
    snapshot(&repo);
    fs::remove_dir_all(cache(&repo)).unwrap();

    assert_eq!(
        fs::read_to_string(editing(&repo, "after-local").join("cache/result")).unwrap(),
        "local"
    );
    assert_eq!(archives(&repo), BTreeSet::from(["local".into()]));

    publish(&repo, "new-checkout");
    assert_eq!(archives(&repo), BTreeSet::from(["new-checkout".into()]));

    repo.warm(&["prune"]);
    assert!(!editing(&repo, "after-prune").join("cache").exists());
}

fn retired_checkout_keeps_latest(retire: impl FnOnce(&Sample, &Path)) {
    let repo = project(
        r#"{
            copyToNewCheckouts: ["cache"],
            profiles: [
                {
                    executable: "sh",
                    caches: [{ directory: "out", copyToNewCheckouts: true }]
                }
            ]
        }"#,
    );

    let generate = |value| {
        build(
            &repo,
            &[
                "sh",
                "-ec",
                r#"mkdir -p cache out; printf %s "$1" > cache/result; printf profile-%s "$1" > out/result"#,
                "build",
                value,
            ],
        );
        checkout(&repo)
    };
    let first = generate("alpha");
    lock_checkout(&repo, &first);

    let second = generate("beta");
    unlock(&repo, &first);

    assert_eq!(
        fs::read_to_string(editing(&repo, "after-second").join("cache/result")).unwrap(),
        "beta"
    );

    lock_checkout(&repo, &second);
    assert_eq!(build(&repo, &["sh", "-ec", "cat cache/result"]), "alpha");

    unlock(&repo, &second);
    let both = ["alpha", "beta", "profile-alpha", "profile-beta"]
        .map(String::from)
        .into_iter()
        .collect();
    assert_eq!(archives(&repo), both);

    lock_checkout(&repo, &first);
    retire(&repo, &second);
    unlock(&repo, &first);

    assert_eq!(
        archives(&repo),
        BTreeSet::from(["alpha".into(), "profile-alpha".into()])
    );
    assert_eq!(
        fs::read_to_string(editing(&repo, "after-cleanup").join("cache/result")).unwrap(),
        "alpha"
    );
}
