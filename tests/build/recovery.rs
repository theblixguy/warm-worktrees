use super::support::Sample;
use serde_json::{Value, json};
use std::fs;

#[test]
fn retry_after_a_failed_build_restores_the_callers_configured_cache() {
    let sample = Sample::new(&[
        (
            "warm.json5",
            "{ copyToNewCheckouts: ['objects'], poolSize: 1 }",
        ),
        (".gitignore", "objects/\n"),
    ]);
    fs::create_dir(sample.repo.join("objects")).unwrap();
    fs::write(sample.repo.join("objects/input"), "original").unwrap();

    let failed = sample
        .cmd()
        .args([
            "run",
            "--",
            "sh",
            "-ec",
            "test -f objects/input; echo broken > objects/input; exit 42",
        ])
        .output()
        .unwrap();

    assert_eq!(failed.status.code(), Some(42));
    assert_eq!(
        sample.warm(&["run", "--", "cat", "objects/input"]),
        "original"
    );
}

#[test]
fn a_corrupt_build_record_blocks_inspection_and_checkout_reuse() {
    let sample = Sample::new(&[]);
    sample.warm(&["run", "--", "true"]);

    let record_path = sample.repo.join(".git/warm/build-1.last-build.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    record["signature"] = json!("incomplete");
    fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    for args in [&["pool", "list"][..], &["run", "--", "true"]] {
        let result = sample.cmd().args(args).output().unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("build-1.last-build.json"));
    }
}

#[test]
fn recreating_a_removed_checkout_restores_its_saved_cache() {
    let sample = Sample::new(&[
        ("warm.json5", "{copyToNewCheckouts:['objects'],poolSize:1}"),
        (".gitignore", "objects/"),
    ]);
    sample.warm(&[
        "run",
        "--",
        "sh",
        "-ec",
        "mkdir objects; echo compiled > objects/value",
    ]);
    let first = super::latest(&sample);
    super::support::git(
        &sample.repo,
        &[
            "worktree",
            "remove",
            "--force",
            first["checkout"].as_str().unwrap(),
        ],
    );

    assert_eq!(
        sample.warm(&["run", "--", "cat", "objects/value"]),
        "compiled\n"
    );
    let next = super::latest(&sample);
    assert_eq!(next["createdCheckout"], true);
    assert_eq!(next["reuse"]["restoredCaches"], json!(["objects"]));
    assert!(next["sync"]["previousRef"].is_null());
}

#[test]
fn a_command_launch_error_keeps_the_completed_restore_time() {
    let sample = Sample::new(&[
        ("warm.json5", "{copyToNewCheckouts:['objects']}"),
        (".gitignore", "objects/"),
    ]);
    fs::create_dir(sample.repo.join("objects")).unwrap();
    fs::write(sample.repo.join("objects/value"), "compiled").unwrap();
    let failed = sample
        .cmd()
        .args(["run", "--", "missing-warm-test-program"])
        .output()
        .unwrap();

    assert!(!failed.status.success());
    let report = super::latest(&sample);
    assert_eq!(report["reuse"]["restoredCaches"], json!(["objects"]));
    assert!(report["restoreMs"].as_f64().unwrap() > 0.0);
}
