#[path = "support/git_environment.rs"]
mod git_environment;
#[path = "../examples/support/statistics.rs"]
mod statistics;

use serde_json::Value;
use std::process::Command;

#[test]
fn timings_use_the_arithmetic_mean_across_rounds() {
    let mean = statistics::mean_time([1.0, 2.0, 12.0].into_iter()).unwrap();
    assert!((mean - 5.0).abs() < f64::EPSILON, "mean was {mean}");
    assert!(statistics::mean_time(std::iter::empty()).is_err());
}

#[test]
fn disk_medians_use_the_middle_of_even_and_odd_samples() {
    assert_eq!(statistics::median_bytes(vec![]), None);
    assert_eq!(statistics::median_bytes(vec![100, -20, -5]), Some(-5));
    assert_eq!(statistics::median_bytes(vec![100, -4, -20, 10]), Some(3));
}

#[test]
fn benchmark_rejects_extra_commands_and_invalid_rounds() {
    for args in [["--", "true"], ["--runs", "0"]] {
        let output = benchmark().args(args).output().unwrap();
        assert!(!output.status.success());
        assert_eq!(output.stdout, b"");
        assert_ne!(output.stderr, b"");
    }
}

#[test]
fn direct_and_managed_builds_verify_outputs_in_both_worktrees() {
    let output = benchmark().output().unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["rounds"], 3);

    for method in ["direct", "warm"] {
        assert!(result[method].get("samples").is_none());
        for step in ["firstBuild", "unchanged", "edited", "switched"] {
            assert!(result[method]["meanMs"][step].as_f64().unwrap() > 0.0);
        }
    }
}

#[test]
fn comparison_table_converts_measurements_and_compares_each_method() {
    let directory = tempfile::tempdir().unwrap();
    let report = directory.path().join("summary.json");
    let row = |direct_ms, warm_ms, direct_mib, warm_mib| {
        serde_json::json!({
            "direct": {"elapsedMs": direct_ms, "cumulativeBytes": direct_mib * 1_048_576},
            "warm": {"elapsedMs": warm_ms, "cumulativeBytes": warm_mib * 1_048_576}
        })
    };
    let steps = serde_json::json!({
        "first": row(3333, 1000, 5, 4),
        "unchanged": row(500, 400, 5, 4),
        "edited": row(2700, 1500, 7, 4),
        "switch": row(2800, 2100, 12, 4),
        "fresh": row(2667, 1000, 20, 5),
        "total": row(12000, 6000, 20, 5)
    });
    let data = serde_json::json!({"sequential": {"roundsPerMethod": 3, "steps": steps}});
    std::fs::write(&report, data.to_string()).unwrap();

    let output = example("comparison_table").arg(report).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let table = String::from_utf8(output.stdout).unwrap();
    assert!(table.contains("| Build A from scratch | 3.33 s | 1.00 s |"));
    assert_eq!(
        table.lines().last(),
        Some(
            "| All five builds | 12.00 s | 6.00 s | 6.00 s less (50.0%) | 20.0 MiB | 5.0 MiB | 15.0 MiB less (75.0%) |"
        )
    );
}

#[test]
fn cache_copy_benchmark_reports_the_cache_and_compiler_work_for_each_emit_policy() {
    let mut command = example("cache_copy_benchmark");
    command.args([
        "--warm",
        env!("CARGO_BIN_EXE_warm"),
        "--tool",
        "emit",
        "--runs",
        "2",
    ]);
    if let Some(compiler) = std::env::var_os("WARM_TEST_TSC") {
        command.arg("--tsc").arg(compiler);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(report.get("samples").is_none());
    let summaries = report["summaries"].as_array().unwrap();
    assert_eq!(summaries.len(), 3);
    for (policy, restored) in [
        ("direct", &[][..]),
        ("cold", &[][..]),
        ("outputs", &["dist"][..]),
    ] {
        let summary = summaries
            .iter()
            .find(|row| row["policy"] == policy)
            .unwrap();
        assert!(summary["meanOriginalBuildMs"].as_f64().unwrap() > 0.0);
        assert!(summary["meanEditedBuildMs"].as_f64().unwrap() > 0.0);
        let outcomes = summary["outcomes"].as_array().unwrap();
        assert_eq!(outcomes.len(), 1);
        let outcome = &outcomes[0];
        assert_eq!(outcome["rounds"], 2);
        assert_eq!(outcome["restoredCaches"], serde_json::json!(restored));
        for revision in ["originalBuild", "editedBuild"] {
            assert!(outcome["compilerWork"][revision]["types"].as_u64().unwrap() > 0);
        }
        if restored.is_empty() {
            assert_eq!(outcome["obsoleteOutput"], false);
        }
    }
}

fn example(name: &str) -> Command {
    let mut command = crate::git_environment::command(env!("CARGO"));
    command.args(["run", "--locked", "--quiet", "--example", name, "--"]);
    command
}

fn benchmark() -> Command {
    let mut command = example("benchmark");
    command.args(["--warm", env!("CARGO_BIN_EXE_warm")]);
    command
}
