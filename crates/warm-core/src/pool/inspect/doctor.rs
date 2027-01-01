use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use serde_json::json;

use super::free_bytes;
use crate::Format;
use crate::config::Config;
use crate::filesystem::file_lock;
use crate::pool::BuildCheckoutId;
use crate::pool::checkout::{checked_checkout_path, verified_worktree};
use crate::pool::job::job_group_is_running;
use crate::pool::machine::Machine;
use crate::pool::state::ids;
use crate::repo::worktrees::{GitWorktree, list_worktrees};
use crate::repo::{self, Repo, git_text};

#[derive(serde::Serialize)]
struct LockedCheckout<'a> {
    path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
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
