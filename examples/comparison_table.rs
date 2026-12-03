use anyhow::{Context, Result, ensure};
use clap::Parser;
use serde::Deserialize;
use std::{fs::File, path::PathBuf};

#[derive(Parser)]
#[command(about = "Print a Markdown table from a sequential build summary.")]
struct Options {
    file: PathBuf,
}

#[derive(Deserialize)]
struct Report {
    sequential: Sequential,
}

#[derive(Deserialize)]
struct Sequential {
    steps: Steps,
}

#[derive(Deserialize)]
struct Steps {
    first: Comparison,
    unchanged: Comparison,
    edited: Comparison,
    switch: Comparison,
    fresh: Comparison,
    total: Comparison,
}

#[derive(Deserialize)]
struct Comparison {
    direct: Measurement,
    warm: Measurement,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Measurement {
    elapsed_ms: f64,
    cumulative_bytes: f64,
}

fn main() -> Result<()> {
    let file = Options::parse().file;
    let input = File::open(&file).with_context(|| file.display().to_string())?;
    let report: Report =
        serde_json::from_reader(input).with_context(|| file.display().to_string())?;
    let steps = report.sequential.steps;
    let rows = [
        ("Build A from scratch", steps.first),
        ("Rebuild A without edits", steps.unchanged),
        ("Edit one file in A and rebuild", steps.edited),
        ("Build B (Warm reuses the build checkout)", steps.switch),
        ("Build C (Warm creates a build checkout)", steps.fresh),
        ("All five builds", steps.total),
    ];
    for (label, row) in &rows {
        ensure!(
            row.direct.elapsed_ms > 0.0 && row.warm.elapsed_ms > 0.0,
            "{label} needs positive build times."
        );
    }

    println!(
        "| Build | Direct | Warm | Time vs direct | Direct disk | Warm disk | Disk vs direct |"
    );
    println!("| --- | ---: | ---: | ---: | ---: | ---: | ---: |");
    for (label, row) in rows {
        let direct_seconds = row.direct.elapsed_ms / 1000.0;
        let warm_seconds = row.warm.elapsed_ms / 1000.0;
        let direct_mib = row.direct.cumulative_bytes / 1_048_576.0;
        let warm_mib = row.warm.cumulative_bytes / 1_048_576.0;
        println!(
            "| {label} | {direct_seconds:.2} s | {warm_seconds:.2} s | {} | {direct_mib:.1} MiB | {warm_mib:.1} MiB | {} |",
            difference(direct_seconds, warm_seconds, "s", 2),
            difference(direct_mib, warm_mib, "MiB", 1)
        );
    }
    Ok(())
}

fn difference(direct: f64, warm: f64, unit: &str, precision: usize) -> String {
    let delta = warm - direct;
    if delta == 0.0 {
        return "Same".to_owned();
    }

    let direction = if delta < 0.0 { "less" } else { "more" };
    let amount = delta.abs();
    let percent = if direct > 0.0 {
        format!(" ({:.1}%)", amount / direct * 100.0)
    } else {
        String::new()
    };
    format!("{amount:.precision$} {unit} {direction}{percent}")
}
