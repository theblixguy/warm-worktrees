use super::BuildCheckoutId;
use super::checkout::{checked_checkout_path, reuse_blocker, verified_worktree};
use super::edit;
use super::inspect::{free_bytes, last_used};
use super::job::job_group_is_running;
use super::machine::FreeSpaceTarget;
use super::state::ids;
use crate::config::{SnapshotRetirement, prune_cache_snapshots};
use crate::filesystem::{file_lock, remove};
use crate::repo::worktrees::{GitWorktree, list_worktrees};
use crate::repo::{Repo, git_text};
use anyhow::{Context, Result, ensure};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

/// Selects a preview of eligible paths or removal from disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Removal {
    Preview,
    Apply,
}

/// Selects build checkouts by free-space target or by how many recent checkouts to keep.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum PrunePolicy {
    FreeSpace(FreeSpaceTarget),
    Retention {
        keep: u64,
        minimum_age: Option<Duration>,
    },
}

/// Identifies one numbered checkout or all eligible build checkouts.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum CheckoutSelection<'a> {
    All,
    Number(&'a str),
}

/// The checkouts selected for reclamation and the bytes still needed to reach the target.
pub(super) struct Reclaimed {
    paths: Vec<PathBuf>,
    pub(super) shortfall: u64,
}

struct Candidate {
    id: BuildCheckoutId,
    modified: SystemTime,
    missing: bool,
}

/// Prints eligible build checkouts and applies the chosen removal policy in apply mode.
///
/// # Errors
///
/// Returns an error if Warm cannot inspect the pool or safely remove a selected checkout.
pub fn prune_builds(
    pool: &mut crate::pool::LockedPool,
    policy: PrunePolicy,
    mode: Removal,
) -> Result<()> {
    let repo = &pool.repo;
    let target = match policy {
        PrunePolicy::Retention { keep, minimum_age } => {
            return retention(repo, keep, minimum_age, mode);
        }
        PrunePolicy::FreeSpace(target) => target,
    };

    let reclaimed = reclaim(repo, target, mode, None)?;
    for path in reclaimed.paths {
        println!("{}", path.display());
    }
    if reclaimed.shortfall > 0 {
        match mode {
            Removal::Preview => {
                eprintln!("warm: below the target. Listing eligible checkouts in removal order.");
            }
            Removal::Apply => eprintln!(
                "warm: {} bytes short of the free-space target.",
                reclaimed.shortfall
            ),
        }
    }

    Ok(())
}

/// Previews or removes a numbered build checkout or all eligible build checkouts.
///
/// # Errors
///
/// Returns an error if the checkout is unknown, in use or unsafe to remove.
pub fn remove_selected(
    pool: &mut crate::pool::LockedPool,
    selection: CheckoutSelection<'_>,
    mode: Removal,
) -> Result<()> {
    let repo = &pool.repo;
    let listed = list_worktrees(&repo.source)?;
    let known = BuildCheckoutId::owned(repo)?;
    let keys = match selection {
        CheckoutSelection::Number(number) => {
            let id = known
                .into_iter()
                .find(|id| id.number() == number)
                .with_context(|| format!("Unknown build checkout: {number}"))?;
            vec![id]
        }
        CheckoutSelection::All => known
            .into_iter()
            .filter(|id| {
                !listed
                    .iter()
                    .any(|t| t.path == repo.pool.join(id) && reuse_blocker(t).is_some())
            })
            .collect(),
    };

    remove_checkouts(repo, keys, &listed, mode)
}

/// Previews or removes idle editing worktrees, saved caches and eligible build checkouts.
///
/// # Errors
///
/// Returns an error if store access or removal fails. Earlier removals may have completed.
pub fn prune(pool: &mut crate::pool::LockedPool, mode: Removal) -> Result<()> {
    let repo = &pool.repo;
    let listed = list_worktrees(&repo.source)?;
    let active = edit::active_sources(repo)?;

    for id in ids(&repo.state, "edit-", ".json")? {
        let path = checked_checkout_path(repo, &id)?;
        if path == repo.source || active.contains(&path) {
            continue;
        }

        match edit::status(repo, &id, &listed) {
            Ok(edit::Status::Idle) => {}
            Ok(edit::Status::Assigned) => continue,
            Err(error) => {
                eprintln!("warm: skipping {}: {error:#}", path.display());
                continue;
            }
        }

        if mode == Removal::Apply {
            git_text(
                &repo.source,
                [
                    "worktree",
                    "remove",
                    "--force",
                    path.to_str().context("invalid worktree path")?,
                ],
            )?;
            remove(&repo.state.join(format!("{id}.json")))?;
        }

        println!("{}", path.display());
    }

    if let Some(snapshot_directory) = prune_cache_snapshots(repo, mode)? {
        println!("{}", snapshot_directory.display());
    }

    retention(repo, 0, None, mode)
}

/// Selects idle build checkouts to meet a free-space target and reports any shortfall.
///
/// A preview lists candidates in removal order. Apply mode checks the available space after each
/// removal.
///
/// # Errors
///
/// Returns an error if free space cannot be measured or a checkout cannot be removed safely.
pub(super) fn reclaim(
    repo: &Repo,
    target: FreeSpaceTarget,
    mode: Removal,
    deadline: Option<Instant>,
) -> Result<Reclaimed> {
    let target = target.bytes();
    let mut free = free_bytes(&repo.pool)?;
    let mut paths = vec![];

    if free < target {
        let listed = list_worktrees(&repo.source)?;
        for candidate in candidates(repo, &listed)?.into_iter().rev() {
            if candidate.missing {
                continue;
            }

            let id = candidate.id;
            check_removal(repo, &id, &listed)?;
            paths.push(repo.pool.join(&id));
            if mode == Removal::Apply {
                remove_build(repo, &id, deadline)?;
                free = free_bytes(&repo.pool)?;
                if free >= target {
                    break;
                }
            }
        }
    }

    Ok(Reclaimed {
        paths,
        shortfall: target.saturating_sub(free),
    })
}

fn check_removal(repo: &Repo, id: &BuildCheckoutId, listed: &[GitWorktree]) -> Result<()> {
    let path = checked_checkout_path(repo, id)?;
    ensure!(
        path != repo.source,
        "Leave the build checkout before removing it."
    );
    ensure!(
        file_lock::try_acquire(&repo.state.join(format!("{id}.lock")))?.is_some()
            && !job_group_is_running(&repo.state.join(format!("{id}.job")))?,
        "Build checkout {} is in use.",
        id.number()
    );

    if path.try_exists()? || listed.iter().any(|t| t.path == path) {
        ensure!(
            verified_worktree(repo, &path, listed)?.is_detached(),
            "Build checkout has a branch checked out: {}",
            path.display()
        );
    }

    Ok(())
}

fn remove_build(repo: &Repo, id: &BuildCheckoutId, deadline: Option<Instant>) -> Result<()> {
    let retirement = SnapshotRetirement::for_checkout_removal(repo, deadline)?;

    check_removal(repo, id, &list_worktrees(&repo.source)?)?;
    let path = checked_checkout_path(repo, id)?;

    if path.try_exists()? {
        git_text(
            &repo.source,
            [
                "worktree",
                "remove",
                "--force",
                path.to_str().context("invalid worktree path")?,
            ],
        )?;
    }

    if let Some(retirement) = retirement {
        retirement.retire(id)?;
    }
    crate::mirror::clear_export_staging(repo, &path)?;
    for path in [
        crate::mirror::manifest_path(repo, id),
        crate::config::output_manifest_path(repo, id),
        crate::config::preparation_state_path(repo, id),
        super::LastSuccessfulBuild::path(repo, id),
        repo.state.join(format!("{id}.job")),
        repo.state.join(format!("{id}.owned")),
        crate::build::history::Pending::path(repo, id),
    ] {
        remove(&path)?;
    }
    Ok(())
}

fn candidates(repo: &Repo, listed: &[GitWorktree]) -> Result<Vec<Candidate>> {
    let mut idle = vec![];

    for id in BuildCheckoutId::owned(repo)? {
        let path = checked_checkout_path(repo, &id)?;
        let entry = listed.iter().find(|t| t.path == path);
        let missing = !path.try_exists()? && entry.is_none();
        if !(missing || path.is_dir() && entry.is_some_and(|t| t.is_detached() && t.lock.is_none()))
        {
            continue;
        }

        if path != repo.source
            && file_lock::try_acquire(&repo.state.join(format!("{id}.lock")))?.is_some()
            && !job_group_is_running(&repo.state.join(format!("{id}.job")))?
        {
            idle.push(Candidate {
                modified: last_used(repo, &id)?,
                id,
                missing,
            });
        }
    }

    idle.sort_by_key(|r| std::cmp::Reverse(r.modified));
    Ok(idle)
}

fn retention(
    repo: &Repo,
    mut keep: u64,
    minimum_age: Option<Duration>,
    mode: Removal,
) -> Result<()> {
    let listed = list_worktrees(&repo.source)?;
    let mut selected = Vec::new();

    for c in candidates(repo, &listed)? {
        if keep > 0 && !c.missing {
            keep -= 1;
            continue;
        }

        if minimum_age.is_some_and(|age| c.modified.elapsed().unwrap_or_default() < age) {
            continue;
        }

        selected.push(c.id);
    }

    remove_checkouts(repo, selected, &listed, mode)
}

fn remove_checkouts(
    repo: &Repo,
    selected: Vec<BuildCheckoutId>,
    listed: &[GitWorktree],
    mode: Removal,
) -> Result<()> {
    for id in &selected {
        check_removal(repo, id, listed)?;
    }

    for id in selected {
        if mode == Removal::Apply {
            remove_build(repo, &id, None)?;
        }
        println!("{}", repo.pool.join(id).display());
    }

    Ok(())
}
