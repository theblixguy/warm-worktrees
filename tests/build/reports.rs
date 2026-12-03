use super::{
    latest,
    support::{Sample, git, success},
};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

#[test]
fn reports_identify_the_source_when_a_tag_is_also_named_head() {
    let sample = Sample::new(&[]);
    let commit = git(&sample.repo, &["rev-parse", "HEAD"]);
    git(
        &sample.repo,
        &["update-ref", "refs/tags/HEAD", commit.trim()],
    );
    sample.warm(&["run", "--", "true"]);
    assert_eq!(latest(&sample)["sourceRef"], "main");

    git(&sample.repo, &["switch", "--detach", commit.trim()]);
    sample.warm(&["run", "--", "true"]);
    assert_eq!(latest(&sample)["sourceRef"], &commit[..8]);
}

#[test]
fn explain_reports_the_previous_branch_and_paths_reused() {
    let sample = Sample::new(&[
        ("input", "before"),
        (
            "warm.json5",
            "{retain:['build','unused'],resetOnRevisionChange:['out']}",
        ),
    ]);
    let second = sample.root.path().join("second");
    git(
        &sample.repo,
        &[
            "worktree",
            "add",
            "-qb",
            "feature",
            second.to_str().unwrap(),
        ],
    );
    sample.warm(&[
        "run",
        "--",
        "sh",
        "-ec",
        "mkdir build out; cp input build/value",
    ]);

    let first = sample.warm(&["explain"]);
    assert!(first.contains("Created build checkout 1"));
    assert!(!first.contains("Kept during sync"));

    fs::write(second.join("input"), "after").unwrap();
    let out = success(
        sample
            .cmd()
            .current_dir(&second)
            .args(["run", "--", "cat", "build/value"])
            .output()
            .unwrap(),
    );
    assert_eq!(out, "before");

    let report = latest(&sample);
    assert_eq!(report["sourceRef"], "feature");
    assert_eq!(
        report["sync"],
        json!({
            "previousRef": "main",
            "kept": ["build/"],
            "cleared": ["out"]
        })
    );

    git(&second, &["branch", "-m", "renamed"]);
    let explanation = sample.warm(&["explain"]);

    assert!(explanation.contains("succeeded on feature"));
    assert!(explanation.contains("previous build on main"));

    for expected in ["Kept during sync build/", "Cleared on edit out"] {
        assert!(
            explanation
                .lines()
                .any(|line| { line.split_whitespace().eq(expected.split_whitespace()) }),
            "{explanation}"
        );
    }

    assert!(!explanation.contains("unused"));

    let failed = sample
        .cmd()
        .current_dir(second)
        .args(["run", "--", "false"])
        .output()
        .unwrap();

    assert_eq!(failed.status.code(), Some(1));
    assert!(
        sample
            .warm(&["explain"])
            .starts_with("Build failed on renamed (exit 1)")
    );

    sample.warm(&["run", "--", "true"]);
    let recovered = sample.warm(&["explain"]);

    for absent in ["Created", "previous build", "Kept during sync"] {
        assert!(!recovered.contains(absent), "{recovered}");
    }
}

#[test]
fn failed_phase_records_time_without_running_later_phases() {
    let sample = Sample::new(&[("input", "file")]);
    let fail = |config: &str, message: &str| {
        fs::write(sample.repo.join("warm.json5"), config).unwrap();

        let result = sample.cmd().args(["run", "--", "true"]).output().unwrap();
        assert_eq!(result.status.code(), Some(1));

        let report = latest(&sample);
        assert!(
            report["failure"].as_str().unwrap().contains(message),
            "{report}"
        );

        report
    };
    let sync = fail("{retain:['input']}", "tracked path input");
    assert!(sync["syncMs"].as_f64().unwrap() > 0.0);
    assert_eq!(sync["buildMs"].as_f64(), Some(0.0));
    assert_eq!(sync["deliveryMs"].as_f64(), Some(0.0));

    let preparation = fail(
        "{prepare:[{run:['sh','-c','sleep 0.12; exit 23'],inputs:['input'],outputs:['generated']}]}",
        "Preparation failed (exit 23)",
    );

    assert!(preparation["syncMs"].as_f64().unwrap() > 0.0);
    assert!(preparation["buildMs"].as_f64().unwrap() >= 100.0);
    assert_eq!(preparation["deliveryMs"].as_f64(), Some(0.0));
    assert_eq!(
        preparation["reuse"]["preparation"],
        json!([{
            "executable": "sh", "reason": "No saved inputs for this step"
        }])
    );

    let delivery = fail("{outputs:['product']}", "Build did not produce product");

    for phase in ["syncMs", "buildMs", "deliveryMs"] {
        assert!(delivery[phase].as_f64().unwrap() > 0.0, "missing {phase}");
    }
}

#[test]
fn explain_reads_the_latest_report_independently_of_older_corrupt_reports() {
    let sample = Sample::new(&[]);
    sample.warm(&["run", "--", "echo", "older"]);

    let older =
        PathBuf::from(latest(&sample)["log"].as_str().unwrap()).with_file_name("report.json");
    sample.warm(&["run", "--", "echo", "latest"]);

    let latest_file =
        PathBuf::from(latest(&sample)["log"].as_str().unwrap()).with_file_name("report.json");
    let old = fs::read(&older).unwrap();

    fs::write(&older, "{").unwrap();
    assert_eq!(latest(&sample)["command"], json!(["echo", "latest"]));

    let history = sample.cmd().arg("history").output().unwrap();
    assert!(!history.status.success());
    assert!(String::from_utf8_lossy(&history.stderr).contains(older.to_str().unwrap()));

    fs::write(older, old).unwrap();
    fs::write(&latest_file, "{").unwrap();

    let explain = sample.cmd().arg("explain").output().unwrap();
    assert!(!explain.status.success());
    assert!(String::from_utf8_lossy(&explain.stderr).contains(latest_file.to_str().unwrap()));

    fs::remove_file(latest_file).unwrap();
    assert_eq!(latest(&sample)["command"], json!(["echo", "older"]));
}

#[test]
fn history_keeps_ten_completed_reports_and_logs_including_failed_commands() {
    let sample = Sample::new(&[]);
    sample.warm(&["run", "--", "printf", "expired"]);

    let first = PathBuf::from(latest(&sample)["log"].as_str().unwrap());
    assert_eq!(fs::read(&first).unwrap(), b"expired");

    for n in 0..9 {
        sample.warm(&["run", "--", "printf", &n.to_string()]);
    }

    let failure = sample
        .cmd()
        .args([
            "run",
            "--",
            "sh",
            "-c",
            "echo partial; echo problem >&2; exit 41",
        ])
        .output()
        .unwrap();

    assert_eq!(failure.status.code(), Some(41));
    assert_eq!(failure.stdout, b"partial\n");
    assert!(String::from_utf8_lossy(&failure.stderr).contains("problem"));

    let reports: Vec<Value> = serde_json::from_str(&sample.warm(&["history", "--json"])).unwrap();
    assert_eq!(reports.len(), 10);
    assert_eq!(reports[0]["exit"], 41);
    assert!(reports[0]["buildMs"].as_f64().unwrap() > 0.0);
    assert_eq!(reports[0]["deliveryMs"].as_f64(), Some(0.0));

    let log = fs::read_to_string(reports[0]["log"].as_str().unwrap()).unwrap();
    assert!(log.contains("partial") && log.contains("problem"));
    assert!(!first.exists());
    assert_eq!(fs::read(reports[9]["log"].as_str().unwrap()).unwrap(), b"0");

    let raw = sample
        .cmd()
        .args(["run", "--raw", "--", "printf", r"\000\377\n"])
        .output()
        .unwrap();

    assert!(raw.status.success());
    assert_eq!(raw.stdout, [0, 255, 10]);
    assert!(latest(&sample)["log"].is_null());
}

#[test]
fn running_build_logs_partial_lines_and_replaces_abandoned_logs() {
    let sample = Sample::new(&[]);
    let pending = sample.repo.join(".git/warm/history/.build-1");
    fs::create_dir_all(&pending).unwrap();
    fs::write(pending.join("build.log"), b"abandoned").unwrap();

    let script = r#"
        printf partial
        for i in $(seq 1 100); do
            if [ "$(cat "$BUILD_LOG")" = partial ]; then exit 0; fi
            sleep .02
        done
        exit 1
    "#;

    let child = sample
        .cmd()
        .env("BUILD_LOG", pending.join("build.log"))
        .args(["run", "--", "sh", "-ec", script])
        .output()
        .unwrap();
    assert_eq!(success(child), "partial");

    let report = latest(&sample);
    assert_eq!(
        fs::read(report["log"].as_str().unwrap()).unwrap(),
        b"partial"
    );
    assert!(!pending.exists());
}
