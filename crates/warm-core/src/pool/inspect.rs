use super::BuildCheckoutId;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use serde_json::json;
use time::OffsetDateTime;
use time::macros::format_description;

use super::checkout::{checked_checkout_path, reuse_blocker, verified_worktree};
use super::edit;
use super::job::{Job, job_group_is_running, process_group_is_running, read_job};
use super::machine::Machine;
use super::queue;
use super::state::ids;
use crate::Format;
use crate::config::Config;
use crate::filesystem::file_lock;
use crate::repo::worktrees::{GitWorktree, list_worktrees};
use crate::repo::{self, CommitId, Repo, git_text};

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BuildRow {
    id: String,
    path: PathBuf,
    #[serde(flatten)]
    activity: Activity,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit: Option<CommitId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_used_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
}

#[derive(serde::Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
enum Activity {
    Idle { job: () },
    Blocked { job: () },
    Allocating { job: Allocation },
    Running { job: Job },
}

#[derive(serde::Serialize)]
struct Allocation {
    source: &'static str,
    command: [String; 0],
}

/// Controls whether a checkout listing includes the space allocated on disk.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum Details {
    Status,
    Full,
    WithSizes,
}

#[derive(serde::Serialize)]
struct EditRow<'worktree> {
    path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<&'worktree str>,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(serde::Serialize)]
struct LockedCheckout<'a> {
    path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
}

impl Activity {
    fn label(&self) -> &'static str {
        match self {
            Self::Idle { .. } => "available",
            Self::Blocked { .. } => "blocked",
            Self::Allocating { .. } | Self::Running { .. } => "building",
        }
    }
}

/// Prints checkout assignments, queued builds and active machine permits.
///
/// # Errors
///
/// Returns an error if Warm cannot read the repository, machine settings or job records.
pub fn status(pool: &crate::pool::LockedPool, format: Format) -> Result<()> {
    let repo = &pool.repo;
    let listed = list_worktrees(&repo.source)?;
    let machine = Machine::open()?;
    let settings = machine.settings()?;
    let jobs = machine.jobs()?;
    let builds = build_rows(repo, &listed, Details::Status)?;
    let mut edits = vec![];

    for id in ids(&repo.state, "edit-", ".json")? {
        let path = checked_checkout_path(repo, &id)?;
        let branch = listed
            .iter()
            .find(|t| t.path == path)
            .and_then(|t| t.branch_name());
        let (state, reason) = match edit::status(repo, &id, &listed) {
            Ok(state) => (state.label(), None),
            Err(e) => ("blocked", Some(format!("{e:#}"))),
        };

        edits.push(EditRow {
            path,
            branch,
            state,
            reason,
        });
    }

    let queued_jobs = queue::queued_jobs(repo)?;
    let queued: Vec<_> = queued_jobs
        .iter()
        .map(|job| format!("{} {}", job.source.display(), job.command.join(" ")))
        .collect();

    if format == Format::Json {
        let report = json!({
            "edits": edits,
            "builds": builds,
            "queuedJobs": queued_jobs,
            "queued": queued,
            "machine": { "limit": settings.max_concurrent, "jobs": jobs },
        });
        println!("{report}");
        return Ok(());
    }

    if builds.is_empty() && edits.is_empty() && queued.is_empty() && jobs.is_empty() {
        println!("No managed worktrees or builds.");
        return Ok(());
    }

    for row in &edits {
        println!(
            "{}  {}  {}  {}",
            row.state,
            row.branch.unwrap_or("(detached)"),
            row.path.display(),
            row.reason.as_deref().unwrap_or("")
        );
    }

    for row in &builds {
        let job = match &row.activity {
            Activity::Running { job } => Some(job.command.join(" ")),
            _ => None,
        };
        print!("{}  {}", row.activity.label(), row.path.display());
        if let Some(detail) = row.reason.as_deref().or(job.as_deref()) {
            print!("  {detail}");
        }

        println!();
    }

    for job in jobs {
        println!(
            "machine  {}  {}",
            job.source.display(),
            job.command.join(" ")
        );
    }

    for cmd in &queued {
        println!("queued  {cmd}");
    }

    Ok(())
}

/// Prints the repository's build checkouts with the requested level of detail.
///
/// # Errors
///
/// Returns an error if Warm cannot inspect pool state or obtain the requested sizes.
pub fn list(pool: &crate::pool::LockedPool, details: Details, format: Format) -> Result<()> {
    let repo = &pool.repo;
    let rows = build_rows(repo, &list_worktrees(&repo.source)?, details)?;
    if format == Format::Json {
        println!("{}", serde_json::to_string(&rows)?);
    } else {
        for row in rows {
            print!("{}  {}", row.id, row.path.display());
            if let Some(bytes) = row.bytes {
                print!("  {bytes} bytes");
            }

            if let Some(reason) = row.reason {
                print!("  {reason}");
            }

            println!();
        }
    }

    Ok(())
}

/// Checks project settings and checkout registrations and reports available disk space.
///
/// # Errors
///
/// Returns an error for an invalid configuration, an unusable checkout or an unreadable
/// filesystem.
pub fn doctor(pool: &crate::pool::LockedPool, format: Format) -> Result<()> {
    let repo = &pool.repo;
    Config::load(repo)?;
    let machine = Machine::open()?;
    let version = git_text(&repo.source, ["--version"])?;
    let git = version.trim_end();
    let listed = list_worktrees(&repo.source)?;
    let builds = BuildCheckoutId::owned(repo)?;
    let previous = previous_checkouts(repo, &listed, &builds)?;
    let mut locked = vec![];

    for id in builds {
        let path = checked_checkout_path(repo, &id)?;
        let entry = listed.iter().find(|t| t.path == path);

        if let Some(lock) = entry.and_then(|e| e.lock.as_ref()) {
            locked.push(LockedCheckout {
                path,
                reason: lock.reason.as_deref(),
            });
            continue;
        }

        if entry.is_none()
            && !path.try_exists()?
            && previous.iter().any(|p| p.file_name() == path.file_name())
        {
            continue;
        }

        if file_lock::try_acquire(&repo.state.join(format!("{id}.lock")))?.is_some()
            && !job_group_is_running(&repo.state.join(format!("{id}.job")))?
        {
            ensure!(
                verified_worktree(repo, &path, &listed)?.is_detached(),
                "Build checkout has a branch checked out: {}",
                path.display()
            );
        }
    }

    let free = free_bytes(&repo.pool)?;
    let settings = machine.settings()?;

    if format == Format::Json {
        let report = json!({
            "source": repo.source,
            "pool": repo.pool,
            "git": git,
            "minFreeGiB": settings.free_space_target.gib(),
            "limit": settings.max_concurrent,
            "freeBytes": free,
            "lockedCheckouts": locked,
            "previousPoolWorktrees": previous,
        });
        println!("{report}");
    } else {
        println!(
            "{git}\nRepository: {}\nBuild checkouts: {}\nBuild limit across repositories: {}",
            repo.source.display(),
            repo.pool.display(),
            settings.max_concurrent
        );
        if settings.free_space_target.gib() > 0.0 {
            println!(
                "Free-space target: {} GiB",
                settings.free_space_target.gib()
            );
        }

        println!("Available disk space: {free} bytes");
        for checkout in locked {
            println!(
                "Git worktree lock: {}{}",
                checkout.path.display(),
                checkout.reason.map_or_default(|s| format!(" ({s})"))
            );
        }

        if !previous.is_empty() {
            println!("Git lists these worktrees in a previous Warm pool:");
            for p in previous {
                println!("{}", p.display());
            }

            println!(
                "Run `git worktree repair` from the main checkout. Check each old worktree with \
                 `git status --short --ignored` before reclaiming it with `git worktree remove <path>`."
            );
        }
    }

    Ok(())
}

fn build_rows(repo: &Repo, listed: &[GitWorktree], details: Details) -> Result<Vec<BuildRow>> {
    let mut rows = vec![];
    for key in BuildCheckoutId::owned(repo)? {
        let id = key.number().to_owned();
        let path = checked_checkout_path(repo, &key)?;
        let reason = listed
            .iter()
            .find(|t| t.path == path)
            .and_then(reuse_blocker);

        let job = read_job(&repo.state.join(format!("{key}.job")))?;
        let locked = file_lock::try_acquire(&repo.state.join(format!("{key}.lock")))?.is_none();
        let active = locked || process_group_is_running(job.as_ref().and_then(|job| job.group))?;
        let activity = match (active, job) {
            (true, Some(job)) => Activity::Running { job },
            (true, None) => Activity::Allocating {
                job: Allocation {
                    source: "allocating",
                    command: [],
                },
            },
            (false, _) if reason.is_some() => Activity::Blocked { job: () },
            (false, _) => Activity::Idle { job: () },
        };

        let mut row = BuildRow {
            id,
            path,
            reason,
            activity,
            source: None,
            commit: None,
            last_used_at: None,
            bytes: None,
        };

        if !matches!(details, Details::Status) {
            let timestamp: OffsetDateTime = last_used(repo, &key)?.into();
            row.last_used_at = Some(timestamp.format(format_description!(
                "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
            ))?);

            if let Some(last_build) = super::LastSuccessfulBuild::summary(repo, &key)? {
                row.source = Some(last_build.source);
                row.commit = Some(last_build.commit);
            }

            if matches!(details, Details::WithSizes) && row.path.try_exists()? {
                let out = Command::new("/usr/bin/du")
                    .arg("-sk")
                    .arg(&row.path)
                    .output()?;
                ensure!(out.status.success(), "du failed for {}", row.path.display());
                let kb = std::str::from_utf8(&out.stdout)?
                    .split_whitespace()
                    .next()
                    .context("missing du size")?
                    .parse::<u64>()?;
                row.bytes = Some(kb.saturating_mul(1024));
            }
        }

        rows.push(row);
    }

    Ok(rows)
}

fn previous_checkouts<'worktree>(
    repo: &Repo,
    listed: &'worktree [GitWorktree],
    builds: &[BuildCheckoutId],
) -> Result<Vec<&'worktree PathBuf>> {
    let mut known: HashSet<_> = ids(&repo.state, "edit-", ".json")?.into_iter().collect();
    known.extend(builds.iter().map(ToString::to_string));

    let mut previous: Vec<_> = listed
        .iter()
        .map(|worktree| &worktree.path)
        .filter(|path| previous_path(repo, path))
        .collect();

    let known_checkout = |path: &Path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|id| known.contains(id))
    };

    if previous.iter().any(|path| !known_checkout(path)) {
        let recorded = crate::build::history::recorded_checkouts(repo)?;
        previous.retain(|path| known_checkout(path) || recorded.contains(*path));
    }

    Ok(previous)
}

fn previous_path(repo: &Repo, path: &Path) -> bool {
    let Some(pool) = path.parent() else {
        return false;
    };

    let Some(parent) = pool.parent() else {
        return false;
    };

    if pool == repo.pool || parent.file_name().is_none_or(|s| s != ".warm") {
        return false;
    }

    let Some((name, id)) = pool
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.rsplit_once('-'))
    else {
        return false;
    };

    let Some(root) = parent.parent().map(|p| p.join(name)) else {
        return false;
    };

    [root.join(".git"), root, repo.common.clone()]
        .iter()
        .any(|path| repo::pool_path_id(path) == id)
}

/// Returns the newest timestamp among a checkout's usage records, or the Unix epoch if none exist.
///
/// # Errors
///
/// Returns an error if an existing record's metadata cannot be read.
pub(super) fn last_used(repo: &Repo, id: &BuildCheckoutId) -> Result<SystemTime> {
    let mut last = UNIX_EPOCH;
    for path in [
        repo.state.join(format!("{id}.owned")),
        repo.state.join(format!("{id}.job")),
        crate::mirror::manifest_path(repo, id),
        super::LastSuccessfulBuild::path(repo, id),
    ] {
        if let Some(info) = crate::filesystem::metadata(&path)? {
            last = last.max(info.modified()?);
        }
    }

    Ok(last)
}

/// Returns space available to the current user on the nearest existing ancestor's filesystem.
///
/// # Errors
///
/// Returns an error if the filesystem cannot be queried or no ancestor exists.
pub(super) fn free_bytes(path: &Path) -> Result<u64> {
    for ancestor in path.ancestors() {
        match rustix::fs::statvfs(ancestor) {
            Ok(stats) => return Ok(stats.f_bavail * stats.f_frsize),
            Err(rustix::io::Errno::NOENT) => {}
            Err(error) => {
                return Err(std::io::Error::from(error))
                    .with_context(|| format!("Checking disk space at {}", ancestor.display()));
            }
        }
    }

    anyhow::bail!("No existing parent for disk check at {}", path.display())
}
