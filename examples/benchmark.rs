mod support;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use serde::Serialize;
use tempfile::TempDir;

#[derive(Parser)]
struct Options {
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u16).range(2..))]
    runs: u16,
    #[arg(long)]
    disk_volume: Option<PathBuf>,
    #[arg(long)]
    warm: Option<PathBuf>,
}

#[derive(Clone, Copy)]
enum Method<'a> {
    Direct,
    Warm(&'a Path),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(into = "&'static str")]
enum Step {
    FirstBuild,
    Unchanged,
    Edited,
    Switched,
}

struct Round {
    timings: BTreeMap<Step, f64>,
    used_bytes_after_build: Option<BTreeMap<Step, i128>>,
}

#[derive(Serialize)]
struct Report {
    rounds: u16,
    direct: Summary,
    warm: Summary,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    mean_ms: BTreeMap<Step, f64>,
    #[serde(flatten)]
    disk: Option<DiskUsage>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DiskUsage {
    median_used_bytes: i128,
    median_used_bytes_after_build: BTreeMap<Step, i128>,
}

impl Method<'_> {
    fn name(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Warm(_) => "warm",
        }
    }

    fn command(self) -> Command {
        match self {
            Self::Direct => support::isolated_command("swift"),
            Self::Warm(path) => {
                let mut command = support::isolated_command(path);
                command.args(["run", "--raw", "--pool-size", "1", "--", "swift"]);
                command
            }
        }
    }
}

impl From<Step> for &'static str {
    fn from(step: Step) -> Self {
        match step {
            Step::FirstBuild => "firstBuild",
            Step::Unchanged => "unchanged",
            Step::Edited => "edited",
            Step::Switched => "switched",
        }
    }
}

fn main() -> Result<()> {
    let options = Options::parse();
    let warm = support::warm_binary(options.warm)?;
    let mut methods = [Method::Direct, Method::Warm(&warm)];

    let mut direct = Vec::new();
    let mut managed = Vec::new();
    for _ in 0..options.runs {
        for method in methods {
            let sample = measure(method, options.disk_volume.as_deref())?;
            match method {
                Method::Direct => direct.push(sample),
                Method::Warm(_) => managed.push(sample),
            }
        }
        methods.rotate_left(1);
    }

    let report = Report {
        rounds: options.runs,
        direct: summarise(&direct)?,
        warm: summarise(&managed)?,
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn summarise(samples: &[Round]) -> Result<Summary> {
    let first = samples.first().context("Missing benchmark rounds")?;
    let mut mean_ms = BTreeMap::new();
    for &step in first.timings.keys() {
        let values = samples.iter().map(|round| round.timings[&step]);
        mean_ms.insert(step, support::mean_time(values)?);
    }

    let disk = if first.used_bytes_after_build.is_some() {
        let mut after = BTreeMap::new();
        for &step in first.timings.keys() {
            let values = samples
                .iter()
                .filter_map(|round| round.used_bytes_after_build.as_ref())
                .map(|bytes| bytes[&step])
                .collect();
            after.insert(
                step,
                support::median_bytes(values).context("Missing disk samples")?,
            );
        }
        Some(DiskUsage {
            median_used_bytes: after[&Step::Switched],
            median_used_bytes_after_build: after,
        })
    } else {
        None
    };
    Ok(Summary { mean_ms, disk })
}

fn measure(method: Method<'_>, volume: Option<&Path>) -> Result<Round> {
    let temp = match volume {
        Some(path) => TempDir::new_in(path)?,
        None => TempDir::new()?,
    };
    let root = temp.path().canonicalize()?;
    let (first, second) = support::sample_checkouts(&root)?;

    let before = volume.map(support::settled_free_bytes).transpose()?;
    let mut timings = BTreeMap::new();
    let mut disk = BTreeMap::new();

    for (step, checkout, expected) in [
        (Step::FirstBuild, &first, "original"),
        (Step::Unchanged, &first, "original"),
        (Step::Edited, &first, "working edit"),
        (Step::Switched, &second, "feature"),
    ] {
        #[cfg(target_os = "linux")]
        if matches!(step, Step::Edited | Step::Switched) {
            use std::time::{Duration, UNIX_EPOCH};

            // Some Linux Swift drivers compare source modification times in whole seconds.
            let fraction = Duration::from_nanos(u64::from(UNIX_EPOCH.elapsed()?.subsec_nanos()));
            std::thread::sleep(Duration::from_secs(1).saturating_sub(fraction));
        }

        if step == Step::Edited {
            support::write_program(checkout, expected)?;
        }

        let mut cmd = method.command();
        cmd.args(["run", "Sample"])
            .current_dir(checkout)
            .env("WARM_HOME", root.join("machine"))
            .env("SWIFTPM_BUILD_DIR", ".build")
            .env("SWIFTPM_MODULECACHE_OVERRIDE", root.join("modules"))
            .env("CLANG_MODULE_CACHE_PATH", root.join("modules"));

        let start = Instant::now();
        let output = cmd.output()?;
        timings.insert(step, start.elapsed().as_secs_f64() * 1000.0);
        let label: &str = step.into();
        ensure!(
            output.status.success(),
            "{} {label}: {}",
            method.name(),
            String::from_utf8_lossy(&output.stderr)
        );
        let message = String::from_utf8(output.stdout)?;
        ensure!(
            message.trim_end() == expected,
            "{} {label} expected {expected:?}, got {message:?}",
            method.name()
        );

        if let Some(initial) = before {
            disk.insert(step, initial - support::settled_free_bytes(&root)?);
        }
    }

    for worktree in [first, second] {
        ensure!(
            worktree.join(".build").exists() == matches!(method, Method::Direct),
            "unexpected SwiftPM build directory in {}",
            worktree.display()
        );
    }

    Ok(Round {
        timings,
        used_bytes_after_build: before.map(|_| disk),
    })
}
