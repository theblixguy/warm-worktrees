mod pending;

use crate::Format;
use crate::filesystem;
use crate::mirror::WriteBack;
use crate::pool::BuildCheckoutId;
use crate::repo::Repo;
use anyhow::{Context, Result, ensure};
pub(crate) use pending::Pending;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use time::{OffsetDateTime, macros::format_description};
use uuid::Uuid;

/// The timings, exit status and reuse decisions saved for one managed build.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Report {
    pub(crate) source: PathBuf,
    pub(crate) checkout: PathBuf,
    pub(crate) command: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) source_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) created_checkout: Option<bool>,

    pub(crate) queued_ms: f64,
    pub(crate) sync_ms: f64,
    pub(crate) build_ms: f64,
    pub(crate) delivery_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) restore_ms: Option<f64>,

    pub(crate) copied: usize,
    pub(crate) unchanged: usize,
    pub(crate) exit: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) failure: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sync: Option<Sync>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reuse: Option<Reuse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) write_back: Option<WriteBack>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cache: Option<Cache>,
}

/// The previous revision and cache paths kept or cleared during checkout synchronisation.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Sync {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) previous_ref: Option<String>,
    pub(crate) kept: Vec<String>,
    pub(crate) cleared: Vec<PathBuf>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Reuse {
    pub(crate) profile: Option<String>,
    pub(crate) retain: Vec<PathBuf>,
    pub(crate) reset_on_change: Vec<PathBuf>,
    pub(crate) preparation: Vec<Preparation>,
    pub(crate) restored_caches: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) skipped_caches: Vec<SkippedCache>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) compiler_inspection_error: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) compiler_settings_reused: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SkippedCache {
    pub(crate) path: PathBuf,
    pub(crate) reason: String,
}

/// Records whether a preparation step needed to run and, if so, why.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Preparation {
    pub(crate) executable: String,
    pub(crate) reason: Option<String>,
}

/// The hit and miss counts reported by the build tool.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Cache {
    pub(crate) hits: usize,
    pub(crate) misses: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    #[serde(flatten)]
    report: Report,
    id: String,
    finished_at: String,
    log: Option<PathBuf>,
}

struct HistoryId {
    name: String,
    finished_ms: i128,
}

/// Selects the latest build explanation or the recent build history.
#[non_exhaustive]
#[derive(Debug)]
pub enum View {
    History,
    Explain,
}

impl HistoryId {
    fn new() -> Result<Self> {
        let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH)?;
        let finished_ms = i128::try_from(since_epoch.as_millis())?;
        Ok(Self {
            name: format!("{finished_ms}-{}", Uuid::new_v4()),
            finished_ms,
        })
    }

    fn parse(name: &str) -> Option<Self> {
        let (ms, uuid) = name.split_once('-')?;
        if ms.len() != 13 || !ms.bytes().all(|byte| byte.is_ascii_digit()) || uuid.len() != 36 {
            return None;
        }
        Uuid::parse_str(uuid).ok()?;
        Some(Self {
            name: name.to_owned(),
            finished_ms: ms.parse().ok()?,
        })
    }
}

/// Prints completed builds in the requested format, newest first.
///
/// # Errors
///
/// An unreadable or invalid report stops the listing. An explanation also requires a completed
/// build.
pub fn show(pool: &crate::pool::LockedPool, view: &View, format: Format) -> Result<()> {
    let repo = &pool.repo;
    let rows = completed_builds(repo, view)?;
    match view {
        View::Explain => {
            let row = rows.first().context("No managed build has finished")?;
            if format == Format::Json {
                println!("{}", serde_json::to_string(row)?);
            } else {
                explain(&row.report)?;
            }
        }

        View::History if format == Format::Json => println!("{}", serde_json::to_string(&rows)?),
        View::History => {
            for row in rows {
                println!(
                    "{}",
                    format!(
                        "{}  exit {}  {}  {}",
                        row.finished_at,
                        row.report.exit,
                        row.report.command.join(" "),
                        row.log
                            .as_deref()
                            .map_or_default(|p| p.display().to_string())
                    )
                    .trim_end()
                );
            }
        }
    }

    Ok(())
}

/// Returns checkout paths mentioned in the retained build history.
///
/// # Errors
///
/// Returns an error if Warm cannot read the history or interpret a report.
pub(crate) fn recorded_checkouts(repo: &Repo) -> Result<HashSet<PathBuf>> {
    Ok(completed_builds(repo, &View::History)?
        .into_iter()
        .map(|entry| entry.report.checkout)
        .collect())
}

fn completed_builds(repo: &Repo, view: &View) -> Result<Vec<Entry>> {
    let root = repo.state.join("history");
    let mut rows = Vec::new();

    for id in entries(&root)? {
        let folder = root.join(&id.name);
        let path = folder.join("report.json");
        let Some(report) = filesystem::read_json::<Report>(&path)? else {
            continue;
        };
        ensure!(
            report.command.first().is_some_and(|c| !c.is_empty()),
            "{}: invalid command",
            path.display()
        );

        let finished_at = OffsetDateTime::from_unix_timestamp_nanos(id.finished_ms * 1_000_000)?
            .format(format_description!(
                "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
            ))?;

        let log = folder.join("build.log");
        rows.push(Entry {
            report,
            id: id.name,
            finished_at,
            log: filesystem::metadata(&log)?
                .is_some_and(|info| info.is_file())
                .then_some(log),
        });
        if matches!(view, View::Explain) {
            break;
        }
    }

    Ok(rows)
}

fn entries(root: &Path) -> Result<Vec<HistoryId>> {
    let dir = match fs::read_dir(root) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };

    let mut ids = Vec::new();
    for entry in dir {
        let e = entry?;
        if e.file_type()?.is_dir()
            && let Some(id) = e.file_name().to_str().and_then(HistoryId::parse)
        {
            ids.push(id);
        }
    }

    ids.sort_unstable_by(|a, b| b.name.cmp(&a.name));
    Ok(ids)
}

fn explain(r: &Report) -> Result<()> {
    let mut args = r.command.clone();
    if let Some(exe) = Path::new(&args[0]).file_name() {
        args[0] = exe.to_string_lossy().into_owned();
    }

    for arg in &mut args {
        if arg.is_empty() || arg.chars().any(char::is_whitespace) {
            *arg = serde_json::to_string(arg)?;
        }
    }

    let reference = r.source_ref.as_ref().map_or_default(|s| format!(" on {s}"));

    if r.exit == 0 {
        println!("{} succeeded{reference}", args.join(" "));
    } else {
        println!(
            "Build failed{reference} (exit {})\nCommand: {}",
            r.exit,
            args.join(" ")
        );
        if let Some(err) = &r.failure {
            println!("{err}");
        }
    }

    let name = r.checkout.file_name().unwrap_or_default().to_string_lossy();
    let id = BuildCheckoutId::number_in(&name).unwrap_or(&name);

    if r.created_checkout == Some(true) {
        println!("Created build checkout {id}.");
    } else if let Some(prev) = r.sync.as_ref().and_then(|s| s.previous_ref.as_ref()) {
        println!("Reused build checkout {id} from the previous build on {prev}.");
    } else {
        println!("Used build checkout {id}.");
    }

    println!();
    let row = |label: &str, value: &str| println!("  {label:<18}{value}");

    if let Some(sync) = &r.sync {
        if !sync.kept.is_empty() {
            row("Kept during sync", &sync.kept.join(", "));
        }
        if !sync.cleared.is_empty() {
            row("Cleared on edit", &paths(&sync.cleared));
        }
    }

    if r.sync.is_some() || r.build_ms > 0.0 {
        row(
            "Source files",
            &format!("{} copied, {} unchanged", r.copied, r.unchanged),
        );
    }

    if let Some(reuse) = &r.reuse {
        if reuse.compiler_settings_reused {
            row("Compiler settings", "Reused");
        }
        if let Some(error) = &reuse.compiler_inspection_error {
            row("Compiler settings", error);
        }
        if !reuse.restored_caches.is_empty() {
            row("Restored cache", &paths(&reuse.restored_caches));
        }
        for skipped in &reuse.skipped_caches {
            row(
                "Skipped cache",
                &format!("{} ({})", skipped.path.display(), skipped.reason),
            );
        }

        for step in &reuse.preparation {
            row(
                "Prepare",
                &format!(
                    "{} ({})",
                    Path::new(&step.executable)
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy(),
                    step.reason.as_deref().unwrap_or("Reused previous outputs")
                ),
            );
        }
    }

    if let Some(cache) = &r.cache {
        row(
            "Compiler cache",
            &format!("{} hits, {} misses", cache.hits, cache.misses),
        );
    }

    if let Some(profile) = r.reuse.as_ref().and_then(|reuse| reuse.profile.as_deref()) {
        row("Profile", profile);
    }

    if r.build_ms > 0.0 {
        row("Build time", &format!("{} ms", r.build_ms.round()));
    }

    Ok(())
}

fn paths(list: &[PathBuf]) -> String {
    list.iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join(", ")
}
