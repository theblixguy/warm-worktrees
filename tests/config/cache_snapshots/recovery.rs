use super::{build, cache, editing, project, project_with_cache, put, snapshot, state, success};
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

#[test]
fn a_restored_cache_cannot_supply_a_missing_build_output() {
    for output in ["cache/products", "cache/products/app", "cache"] {
        let repo = project(r#"{copyToNewCheckouts: ["cache/products"]}"#);
        put(&cache(&repo), "products/app", "old");
        snapshot(&repo);
        fs::remove_dir_all(cache(&repo)).unwrap();

        let result = repo
            .cmd()
            .args(["run", "--output", output, "--", "true"])
            .output()
            .unwrap();
        assert!(!result.status.success());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains(&format!("Build did not produce {output}")),
            "{error}"
        );
        assert!(!cache(&repo).join("products/app").exists());
    }
}

#[test]
fn a_retry_restores_other_caches_without_returning_old_products() {
    let repo = project(
        r#"{
            poolSize: 1,
            copyToNewCheckouts: ["cache/products", "cache/objects"],
            outputs: ["cache/products/app"]
        }"#,
    );
    put(&cache(&repo), "products/app", "old");
    put(&cache(&repo), "objects/data", "object");
    let failed = repo.cmd().args(["run", "--", "false"]).output().unwrap();
    assert_eq!(failed.status.code(), Some(1));
    build(
        &repo,
        &[
            "sh",
            "-ec",
            "test ! -e cache/products/app
mkdir -p cache/products
cp cache/objects/data cache/products/app",
        ],
    );
    assert_eq!(
        fs::read(cache(&repo).join("products/app")).unwrap(),
        b"object"
    );
}

#[test]
fn saving_a_cache_reports_the_path_of_a_nested_special_file() {
    use rustix::fs::{CWD, Mode, mkfifoat};

    let repo = project_with_cache();
    let directory = cache(&repo).join("build/objects");
    fs::create_dir_all(&directory).unwrap();
    mkfifoat(CWD, directory.join("pipe"), Mode::RUSR | Mode::WUSR).unwrap();

    let output = repo.cmd().args(["cache", "save"]).output().unwrap();
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains("cache/build/objects/pipe"), "{message}");
}

#[test]
fn damaged_snapshot_manifest_allows_a_build_to_use_the_live_cache() {
    for damaged in [
        "{",
        r#"{"names":["cache"],"entries":[{"name":"cache","id":"unknown","fingerprint":"old"}]}"#,
    ] {
        let repo = project_with_cache();
        put(&state(&repo), "cache-snapshots/current.json", damaged);
        put(&cache(&repo), "value", "live cache");

        let output = repo
            .cmd()
            .args(["run", "--", "cat", "cache/value"])
            .output()
            .unwrap();

        assert!(String::from_utf8_lossy(&output.stderr).contains("current.json"));
        assert_eq!(success(output), "live cache");
        assert_eq!(
            fs::read_to_string(state(&repo).join("cache-snapshots/current.json")).unwrap(),
            damaged
        );
    }
}

#[test]
fn unreadable_snapshot_manifest_names_the_file_to_repair() {
    let repo = project_with_cache();
    put(&cache(&repo), "value", "generated");
    snapshot(&repo);
    let manifest = state(&repo).join("cache-snapshots/current.json");
    fs::set_permissions(&manifest, fs::Permissions::from_mode(0o000)).unwrap();

    let output = repo.cmd().args(["cache", "save"]).output().unwrap();
    assert!(
        !output.status.success(),
        "saving caches must read the existing manifest"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(manifest.to_str().unwrap()), "{stderr}");
}

#[test]
fn failed_publication_keeps_every_previous_cache_available_together() {
    let repo = project(r#"{ copyToNewCheckouts: ["first", "second"] }"#);
    for n in ["first", "second"] {
        put(&repo.repo, &format!("{n}/value"), n);
    }

    snapshot(&repo);
    put(&repo.repo, "first/value", "unfinished");
    symlink("/tmp", repo.repo.join("second/link")).unwrap();

    let result = repo.cmd().args(["cache", "save"]).output().unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("outside its directory"));

    for n in ["first", "second"] {
        fs::remove_dir_all(repo.repo.join(n)).unwrap();
    }

    let reader = editing(&repo, "reader");
    for n in ["first", "second"] {
        assert_eq!(fs::read_to_string(reader.join(n).join("value")).unwrap(), n);
    }
}

#[test]
fn interrupted_private_copy_is_replaced_before_publication() {
    let repo = project_with_cache();
    let root = cache(&repo);
    put(&root, "stable", "unmodified");
    put(&root, "active", "one");
    snapshot(&repo);
    put(&root, "active", "two");
    snapshot(&repo);

    let store = state(&repo).join("cache-snapshots");
    let manifest: Value =
        serde_json::from_slice(&fs::read(store.join("current.json")).unwrap()).unwrap();
    let spare = store.join(manifest["entries"][0]["spare"].as_str().unwrap());
    fs::remove_file(spare.join("files.json.zst")).unwrap();
    put(&spare, "data/stable", "partial");
    put(&root, "active", "three");
    snapshot(&repo);
    fs::remove_dir_all(root).unwrap();

    let reader = editing(&repo, "reader");
    assert_eq!(
        fs::read_to_string(reader.join("cache/stable")).unwrap(),
        "unmodified"
    );
    assert_eq!(
        fs::read_to_string(reader.join("cache/active")).unwrap(),
        "three"
    );
}

#[test]
fn failed_publisher_cleans_read_only_staging_without_changing_linked_files() {
    let repo = project_with_cache();
    let staging = state(&repo).join("build-1.output-staging/retired");
    fs::create_dir_all(&staging).unwrap();
    let outside = repo.root.path().join("outside");
    put(&outside, "product", "keep");
    fs::hard_link(outside.join("product"), staging.join("object")).unwrap();
    symlink(&outside, staging.join("directory")).unwrap();
    fs::set_permissions(outside.join("product"), fs::Permissions::from_mode(0o440)).unwrap();
    fs::set_permissions(&staging, fs::Permissions::from_mode(0o440)).unwrap();
    build(&repo, &["sh", "-ec", "mkdir cache; ln -s /tmp cache/link"]);

    assert!(!state(&repo).join("build-1.output-staging").exists());
    assert_eq!(fs::read_to_string(outside.join("product")).unwrap(), "keep");
    assert_eq!(
        fs::metadata(outside.join("product"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o440
    );
}
