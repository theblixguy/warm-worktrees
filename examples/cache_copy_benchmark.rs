#[path = "cache_copy_benchmark/projects.rs"]
mod projects;

mod support;

#[path = "cache_copy_benchmark/typescript.rs"]
mod typescript;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, ValueEnum};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env,
    path::{Path, PathBuf},
    time::Instant,
};
use tempfile::TempDir;

#[derive(Parser)]
#[command(about = "Compare fresh-checkout builds with different cache copy settings.")]
struct Options {
    #[arg(long, value_enum)]
    tool: Vec<Tool>,
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u16).range(1..))]
    runs: u16,
    #[arg(long)]
    disk_volume: Option<PathBuf>,
    #[arg(long)]
    warm: Option<PathBuf>,
    #[arg(long, default_value = "tsc")]
    tsc: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
enum Tool {
    Xcodebuild,
    Cargo,
    Swift,
    Typecheck,
    Emit,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
enum Policy {
    Direct,
    Default,
    Target,
    Selected,
    Entries,
    Cold,
    Products,
    Out,
    BuildInfo,
    Outputs,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Revision {
    Original,
    Feature,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuildReport {
    checkout: PathBuf,
    sync_ms: f64,
    restore_ms: f64,
    delivery_ms: f64,
    reuse: Option<Reuse>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reuse {
    restored_caches: Vec<String>,
}

struct Build {
    checkout: PathBuf,
    elapsed_ms: f64,
    sync_ms: f64,
    restore_ms: f64,
    delivery_ms: f64,
    restored_caches: Vec<String>,
    stdout: String,
}

struct Sample {
    original_build_ms: f64,
    original_build_bytes: Option<i128>,
    original_build_delivery_ms: f64,
    edited_build_sync_ms: f64,
    edited_build_restore_ms: f64,
    edited_build_ms: f64,
    used_bytes: Option<i128>,
    outcome: BuildOutcome,
}

#[derive(PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct BuildOutcome {
    restored_caches: Vec<String>,
    #[serde(flatten)]
    compiler: Option<typescript::Results>,
}

#[derive(Serialize)]
struct ObservedOutcome<'a> {
    rounds: usize,
    #[serde(flatten)]
    outcome: &'a BuildOutcome,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary<'a> {
    tool: Tool,
    policy: Policy,
    mean_original_build_ms: f64,
    mean_edited_build_ms: f64,
    mean_original_build_delivery_ms: f64,
    mean_edited_build_sync_ms: f64,
    mean_edited_build_restore_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    median_original_build_bytes: Option<i128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    median_used_bytes: Option<i128>,
    outcomes: Vec<ObservedOutcome<'a>>,
}

#[derive(Serialize)]
struct Report<'a> {
    #[serde(flatten)]
    versions: BTreeMap<&'static str, String>,
    rounds: u16,
    summaries: Vec<Summary<'a>>,
}

impl Tool {
    fn policies(self, round: usize) -> Vec<Policy> {
        use Policy::{
            BuildInfo, Cold, Default, Direct, Entries, Out, Outputs, Products, Selected, Target,
        };

        let mut policies = match self {
            Self::Cargo => vec![Direct, Default, Target, Entries],
            Self::Xcodebuild => vec![Direct, Default, Selected],
            Self::Swift => vec![Direct, Default, Cold, Products, Out],
            Self::Typecheck => vec![Direct, Cold, BuildInfo],
            Self::Emit => vec![Direct, Cold, Outputs],
        };

        if matches!(self, Self::Typecheck | Self::Emit) {
            if round % 2 == 1 {
                policies.reverse();
            }
        } else {
            let offset = round % policies.len();
            policies.rotate_left(offset);
        }

        policies
    }
}

impl Revision {
    fn message(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Feature => "feature",
        }
    }
}

fn main() -> Result<()> {
    let options = Options::parse();
    let warm = support::warm_binary(options.warm)?;
    let mut tools = if options.tool.is_empty() {
        vec![
            #[cfg(target_os = "macos")]
            Tool::Xcodebuild,
            Tool::Cargo,
            Tool::Swift,
            Tool::Typecheck,
            Tool::Emit,
        ]
    } else {
        options.tool
    };
    tools.sort_unstable();
    tools.dedup();
    ensure!(
        cfg!(target_os = "macos") || !tools.contains(&Tool::Xcodebuild),
        "The Xcode benchmark requires macOS"
    );
    let needs_typescript = tools
        .iter()
        .any(|t| matches!(t, Tool::Typecheck | Tool::Emit));
    let tsc = if needs_typescript {
        resolve_compiler(&options.tsc)?
    } else {
        options.tsc
    };

    let mut scenarios: BTreeMap<_, Vec<Sample>> = BTreeMap::new();
    for round in 0..usize::from(options.runs) {
        for &tool in &tools {
            for policy in tool.policies(round) {
                scenarios.entry((tool, policy)).or_default().push(measure(
                    tool,
                    policy,
                    &warm,
                    &tsc,
                    options.disk_volume.as_deref(),
                )?);
            }
        }
    }

    let mut versions = BTreeMap::new();
    #[cfg(target_os = "macos")]
    versions.insert("macOS", version(Path::new("sw_vers"), "-productVersion")?);
    #[cfg(target_os = "linux")]
    versions.insert("linuxKernel", version(Path::new("uname"), "-r")?);
    versions.insert("rust", version(Path::new("rustc"), "--version")?);

    for (tool, key, binary, arg) in [
        (Tool::Xcodebuild, "xcode", "xcodebuild", "-version"),
        (Tool::Cargo, "cargo", "cargo", "-V"),
        (Tool::Swift, "swift", "swift", "--version"),
    ] {
        if tools.contains(&tool) {
            versions.insert(key, version(Path::new(binary), arg)?);
        }
    }

    if needs_typescript {
        versions.insert("typescript", version(&tsc, "--version")?);
        versions.insert("node", version(Path::new("node"), "--version")?);
    }

    let summaries = scenarios
        .iter()
        .map(|(&(tool, policy), samples)| summarise(tool, policy, samples))
        .collect::<Result<Vec<_>>>()?;
    let report = Report {
        versions,
        rounds: options.runs,
        summaries,
    };
    println!("{}", serde_json::to_string_pretty(&report)?);

    Ok(())
}

fn measure(
    tool: Tool,
    policy: Policy,
    warm: &Path,
    tsc: &Path,
    volume: Option<&Path>,
) -> Result<Sample> {
    let temp = match volume {
        Some(volume) => TempDir::new_in(volume)?,
        None => TempDir::new()?,
    };
    let root = temp.path().canonicalize()?;
    let (first, second) = support::sample_checkouts(&root)?;

    for (checkout, revision) in [(&first, Revision::Original), (&second, Revision::Feature)] {
        projects::prepare(tool, policy, checkout, revision)?;
    }

    let argv = projects::command(tool, tsc)?;
    let before = volume
        .map(|_| support::settled_free_bytes(&root))
        .transpose()?;
    let original_build = build(&root, &first, &argv, policy, warm)?;
    let original_work = projects::verify(tool, policy, &original_build, Revision::Original)?;
    let original_build_bytes = before
        .map(|start| support::settled_free_bytes(&root).map(|end| start - end))
        .transpose()?;

    if policy != Policy::Direct {
        support::git(
            &first,
            &[
                "worktree",
                "lock",
                original_build
                    .checkout
                    .to_str()
                    .context("checkout path is not UTF-8")?,
            ],
        )?;
    }

    let edited_build = build(&root, &second, &argv, policy, warm)?;
    ensure!(
        edited_build.checkout != original_build.checkout,
        "The edited build reused the original checkout."
    );

    let edited_work = projects::verify(tool, policy, &edited_build, Revision::Feature)?;
    let bytes = before
        .map(|start| support::settled_free_bytes(&root).map(|end| start - end))
        .transpose()?;
    projects::check_restored_caches(
        tool,
        policy,
        &original_build.checkout,
        &edited_build.restored_caches,
    )?;

    let compiler = original_work
        .zip(edited_work)
        .map(|(original, edited)| typescript::Results::new(original, edited));
    let mut restored_caches = edited_build.restored_caches;
    restored_caches.sort_unstable();
    Ok(Sample {
        original_build_ms: original_build.elapsed_ms,
        original_build_bytes,
        original_build_delivery_ms: original_build.delivery_ms,
        edited_build_sync_ms: edited_build.sync_ms,
        edited_build_restore_ms: edited_build.restore_ms,
        edited_build_ms: edited_build.elapsed_ms,
        used_bytes: bytes,
        outcome: BuildOutcome {
            restored_caches,
            compiler,
        },
    })
}

fn build(root: &Path, cwd: &Path, argv: &[String], policy: Policy, warm: &Path) -> Result<Build> {
    let mut cmd = if policy == Policy::Direct {
        let (program, arguments) = argv.split_first().context("empty build command")?;
        let mut cmd = support::isolated_command(program);
        cmd.args(arguments);
        cmd
    } else {
        let mut cmd = support::isolated_command(warm);
        cmd.args(["run", "--raw", "--"]).args(argv);
        cmd
    };
    cmd.current_dir(cwd)
        .env("WARM_HOME", root.join("machine"))
        .env("CARGO_TARGET_DIR", "target")
        .env("SWIFTPM_BUILD_DIR", ".build")
        .env("CLANG_MODULE_CACHE_PATH", root.join("modules"))
        .env("SWIFTPM_MODULECACHE_OVERRIDE", root.join("modules"));

    let start = Instant::now();
    let output = cmd.output().with_context(|| format!("starting {cmd:?}"))?;
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    ensure!(
        output.status.success(),
        "{cmd:?}: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout)?;
    if policy == Policy::Direct {
        return Ok(Build {
            checkout: cwd.into(),
            elapsed_ms,
            sync_ms: 0.0,
            restore_ms: 0.0,
            delivery_ms: 0.0,
            restored_caches: vec![],
            stdout,
        });
    }

    let report = support::isolated_command(warm)
        .current_dir(cwd)
        .env("WARM_HOME", root.join("machine"))
        .args(["explain", "--json"])
        .output()?;
    ensure!(
        report.status.success(),
        "warm explain failed: {}",
        String::from_utf8_lossy(&report.stderr)
    );

    let report: BuildReport = serde_json::from_slice(&report.stdout)?;
    Ok(Build {
        checkout: report.checkout,
        elapsed_ms,
        sync_ms: report.sync_ms,
        restore_ms: report.restore_ms,
        delivery_ms: report.delivery_ms,
        restored_caches: report.reuse.map_or_default(|reuse| reuse.restored_caches),
        stdout,
    })
}

fn version(program: &Path, argument: &str) -> Result<String> {
    let out = support::isolated_command(program)
        .arg(argument)
        .output()
        .with_context(|| format!("starting {}", program.display()))?;
    ensure!(
        out.status.success(),
        "{}: {}",
        program.display(),
        String::from_utf8_lossy(&out.stderr)
    );

    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

fn resolve_compiler(path: &Path) -> Result<PathBuf> {
    if path.components().count() > 1 || path.is_absolute() {
        return Ok(path.canonicalize()?);
    }

    for dir in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
        let candidate = dir.join(path);
        if candidate.is_file() {
            return Ok(dir.canonicalize()?.join(path));
        }
    }

    bail!("Pass the TypeScript compiler with --tsc <path>.")
}

fn summarise(tool: Tool, policy: Policy, samples: &[Sample]) -> Result<Summary<'_>> {
    let mut outcomes: Vec<ObservedOutcome<'_>> = Vec::new();
    for sample in samples {
        if let Some(observed) = outcomes
            .iter_mut()
            .find(|entry| *entry.outcome == sample.outcome)
        {
            observed.rounds += 1;
        } else {
            outcomes.push(ObservedOutcome {
                rounds: 1,
                outcome: &sample.outcome,
            });
        }
    }

    let mean = |value: fn(&Sample) -> f64| support::mean_time(samples.iter().map(value));
    let median = |value: fn(&Sample) -> Option<i128>| {
        support::median_bytes(samples.iter().filter_map(value).collect())
    };
    Ok(Summary {
        tool,
        policy,
        mean_original_build_ms: mean(|s| s.original_build_ms)?,
        mean_edited_build_ms: mean(|s| s.edited_build_ms)?,
        mean_original_build_delivery_ms: mean(|s| s.original_build_delivery_ms)?,
        mean_edited_build_sync_ms: mean(|s| s.edited_build_sync_ms)?,
        mean_edited_build_restore_ms: mean(|s| s.edited_build_restore_ms)?,
        median_original_build_bytes: median(|s| s.original_build_bytes),
        median_used_bytes: median(|s| s.used_bytes),
        outcomes,
    })
}
