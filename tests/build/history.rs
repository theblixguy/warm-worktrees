use crate::support::Sample;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::symlink, path::PathBuf};

#[test]
fn explain_reads_counts_and_rounds_time_in_an_older_report() {
    let (sample, _) = saved_report();
    let text = sample.warm(&["explain"]);
    let words: Vec<_> = text.split_whitespace().collect();

    for expected in [
        &["Source", "files", "3", "copied,", "5", "unchanged"][..],
        &["Compiler", "cache", "2", "hits,", "1", "misses"],
        &["Build", "time", "15", "ms"],
    ] {
        assert!(
            words.windows(expected.len()).any(|line| line == expected),
            "{text}"
        );
    }
}

#[test]
fn history_only_advertises_a_regular_log_in_the_entry() {
    let (sample, report) = saved_report();
    let elsewhere = sample.root.path().join("another.log");
    fs::write(&elsewhere, "separate log").unwrap();
    symlink(elsewhere, report.with_file_name("build.log")).unwrap();

    let rows: Value = serde_json::from_str(&sample.warm(&["history", "--json"])).unwrap();
    assert_eq!(rows[0]["log"], Value::Null);
}

#[test]
fn history_rejects_invalid_writeback_records_and_reports_their_path() {
    let (sample, path) = saved_report();
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();

    for invalid in [
        json!("output"),
        json!({ "written": ["output"] }),
        json!({ "written": [], "conflicts": [42] }),
    ] {
        record["writeBack"] = invalid;
        fs::write(&path, record.to_string()).unwrap();

        let result = sample.cmd().args(["history", "--json"]).output().unwrap();
        assert!(!result.status.success(), "accepted {}", record["writeBack"]);
        assert!(String::from_utf8_lossy(&result.stderr).contains(path.to_str().unwrap()));
    }
}

#[test]
fn doctor_can_inspect_current_checkouts_without_reading_an_unrelated_report() {
    let (sample, path) = saved_report();
    sample.warm(&["run", "--", "true"]);
    fs::write(&path, "{").unwrap();

    let doctor: Value = serde_json::from_str(&sample.warm(&["doctor", "--json"])).unwrap();
    assert_eq!(doctor["previousPoolWorktrees"], json!([]));
    assert_eq!(doctor["source"], json!(sample.repo));
}

fn saved_report() -> (Sample, PathBuf) {
    let sample = Sample::new(&[]);
    let entry = sample
        .repo
        .join(".git/warm/history/1710000000000-65a311c4-7766-448d-892c-c587190d9de3");
    fs::create_dir_all(&entry).unwrap();

    let path = entry.join("report.json");
    let report = json!({
        "source": sample.repo,
        "checkout": "/build-1",
        "command": ["make", "test"],
        "queuedMs": 1,
        "syncMs": 2,
        "buildMs": 14.5,
        "deliveryMs": 1,
        "copied": 3,
        "unchanged": 5,
        "exit": 0,
        "cache": { "hits": 2, "misses": 1 }
    });
    fs::write(&path, serde_json::to_vec(&report).unwrap()).unwrap();
    (sample, path)
}
