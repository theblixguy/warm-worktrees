use super::BuildCheckoutId;
use super::checkout::{checked_checkout_path, reuse_blocker};
use super::job::{Job, job_group_is_running};
use super::machine::Machine;
use super::queue::Ticket;
use super::{LastSuccessfulBuild, Lease, edit, prune};
use crate::config::Config;
use crate::filesystem::file_lock;
use crate::repo::worktrees::{GitWorktree, list_worktrees};
use crate::repo::{CommitId, Repo};
use anyhow::{Context, Result, ensure};
use std::thread;
use std::time::{Duration, Instant};

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum CheckoutAffinity {
    SameCommitAndSource,
    SameCommit,
    SameSource,
    Other,
    Unused,
}

/// Waits for a checkout and machine permit, capturing the requested outputs before queuing.
///
/// # Errors
///
/// Returns an error if the request times out or the checkout cannot be prepared.
pub(crate) fn reserve<T>(
    repo: &Repo,
    size: Option<crate::PoolSize>,
    wait: Duration,
    command: &[String],
    config: &Config,
    capture: impl FnOnce() -> Result<T>,
) -> Result<(Lease, T)> {
    let deadline = Instant::now()
        .checked_add(wait)
        .context("wait is too long")?;
    let preference = config.checkout_preference_from_source(repo, command)?;
    let machine = Machine::open()?;
    let pool_size = size.or(config.pool_size).map(u32::from);
    let free_space_target = machine.settings()?.free_space_target;

    let head = repo
        .head
        .as_ref()
        .context("Create an initial commit before starting a build")?;
    let job = Job {
        pid: std::process::id(),
        source: repo.source.clone(),
        command: command.to_vec(),
        group: None,
    };

    let (ticket, versions) = {
        let _guard = file_lock::acquire_until(&repo.state.join("pool.lock"), deadline)?;
        for id in BuildCheckoutId::owned(repo)? {
            ensure!(
                checked_checkout_path(repo, &id)? != repo.source,
                "Cannot start a nested build from a build checkout"
            );
        }

        edit::check_build_source(repo)?;
        crate::mirror::recover(repo)?;

        let versions = capture()?;
        let ticket = Ticket::enqueue(repo, &job)?;

        if free_space_target.bytes() > 0 {
            let result = prune::reclaim(
                repo,
                free_space_target,
                prune::Removal::Apply,
                Some(deadline),
            )?;
            if result.shortfall > 0 {
                eprintln!(
                    "warm: {} bytes short of the free-space target.",
                    result.shortfall
                );
            }
        }

        (ticket, versions)
    };

    let mut notice = Instant::now();
    let mut pause = Duration::from_millis(4);

    loop {
        let guard = file_lock::acquire_until(&repo.state.join("pool.lock"), deadline)?;
        if ticket.is_first(repo)?
            && let Some((lease, listed)) =
                try_reserve_checkout(repo, &machine, pool_size, head, preference.as_deref(), &job)?
        {
            drop(ticket);
            drop(guard);
            lease.open_checkout(repo, &listed, head.as_str())?;
            return Ok((lease, versions));
        }

        drop(guard);
        let now = Instant::now();

        if now >= notice || now >= deadline {
            let holders = machine
                .jobs()?
                .into_iter()
                .map(|j| format!("{} ({})", j.source.display(), j.command.join(" ")))
                .collect::<Vec<_>>();
            let reason = if holders.is_empty() {
                "another build request".to_owned()
            } else {
                holders.join(", ")
            };
            ensure!(
                now < deadline,
                "No build checkout available. Waiting on {reason}"
            );

            eprintln!("warm: waiting on {reason}");
            notice = now + Duration::from_secs(60);
        }

        thread::sleep(pause.min(deadline.saturating_duration_since(now)));
        pause = (pause * 2).min(Duration::from_millis(80));
    }
}

fn try_reserve_checkout(
    repo: &Repo,
    machine: &Machine,
    pool_size: Option<u32>,
    head: &CommitId,
    preference: Option<&str>,
    job: &Job,
) -> Result<Option<(Lease, Vec<GitWorktree>)>> {
    let count = match pool_size {
        Some(count) => count,
        None => machine.settings()?.max_concurrent,
    };
    let mut candidates = Vec::new();
    for n in 1..=count {
        let id = BuildCheckoutId::new(n);
        let last_build = LastSuccessfulBuild::summary(repo, &id)?;
        let rank = match &last_build {
            None => CheckoutAffinity::Unused,
            Some(s) if &s.commit == head && s.source == repo.source => {
                CheckoutAffinity::SameCommitAndSource
            }
            Some(s) if &s.commit == head => CheckoutAffinity::SameCommit,
            Some(s) if s.source == repo.source => CheckoutAffinity::SameSource,
            Some(_) => CheckoutAffinity::Other,
        };

        let matches = preference.is_some()
            && last_build.as_ref().and_then(|s| s.preference.as_deref()) == preference;
        candidates.push((rank, !matches, n, id));
    }

    candidates.sort();
    let listed = list_worktrees(&repo.source)?;
    let mut blocked = vec![];

    for (_, _, _, id) in candidates {
        let path = checked_checkout_path(repo, &id)?;
        let found = listed.iter().find(|t| t.path == path);

        if let Some(reason) = found.and_then(reuse_blocker) {
            blocked.push(format!("{id} ({reason})"));
            continue;
        }

        let status = repo.state.join(format!("{id}.job"));
        let Some(checkout_lock) = file_lock::try_acquire(&repo.state.join(format!("{id}.lock")))?
        else {
            continue;
        };

        if job_group_is_running(&status)? {
            continue;
        }

        let lease = machine.try_admit(|permit, permit_path| {
            Lease::record(
                repo,
                id,
                path,
                [checkout_lock, permit],
                [status, permit_path],
                job,
            )
        })?;
        return Ok(lease.map(|lease| (lease, listed)));
    }
    ensure!(
        blocked.len() != usize::try_from(count)?,
        "No build checkout available. {}",
        blocked.join(", ")
    );

    Ok(None)
}
