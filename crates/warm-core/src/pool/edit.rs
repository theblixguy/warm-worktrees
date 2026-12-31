use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::checkout::{checked_checkout_path, verified_worktree};
use super::job::{process_group_is_running, read_job};
use super::queue::queued_jobs;
use super::safety::{releasable, tracked_conflict};
use super::state::ids;
use crate::config::Config;
use crate::filesystem::{create_private_dir, file_lock, read_json, remove, write_json};
use crate::repo::path::resolve;
use crate::repo::worktrees::{GitWorktree, list_worktrees};
use crate::repo::{CommitId, Repo, git, git_path, git_text, output};

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Record {
    Assigned,
    Idle { commit: CommitId },
}

/// Whether an editing worktree belongs to a branch or is available for another assignment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Status {
    Assigned,
    Idle,
}

/// Selects an existing branch or creates a branch for the editing worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BranchMode {
    Create,
    Checkout,
}

impl Status {
    /// Returns the editing state as it appears in pool status reports.
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Assigned => "assigned",
            Self::Idle => "idle",
        }
    }
}

/// Checks whether the selected worktree is an available editing checkout that must be acquired
/// before use.
///
/// # Errors
///
/// Returns an error for a released checkout at its recorded revision or an unreadable assignment.
pub(super) fn check_build_source(repo: &Repo) -> Result<()> {
    for id in ids(&repo.state, "edit-", ".json")? {
        let path = checked_checkout_path(repo, &id)?;
        if path == repo.source
            && let Some(Record::Idle { commit }) =
                read_json(&repo.state.join(format!("{id}.json")))?
        {
            let listed = list_worktrees(&repo.source)?;
            let entry = verified_worktree(repo, &path, &listed)?;
            ensure!(
                !(entry.is_detached() && entry.head.as_ref() == Some(&commit)),
                "Acquire this worktree before building"
            );
        }
    }

    Ok(())
}

/// Assigns an editing checkout to the requested branch and prints its path.
///
/// # Errors
///
/// Returns an error if the branch cannot be used or Warm cannot safely create or reuse a checkout.
pub fn acquire(pool: &mut crate::pool::LockedPool, branch: &str, mode: BranchMode) -> Result<()> {
    let repo = &pool.repo;
    ensure!(
        !branch.starts_with('-')
            && git_text(&repo.source, ["check-ref-format", "--branch", branch])?.strip_suffix('\n')
                == Some(branch),
        "Invalid branch name"
    );

    let listed = list_worktrees(&repo.source)?;
    if let Some(worktree) = listed.iter().find(|t| t.branch_name() == Some(branch)) {
        ensure!(
            mode == BranchMode::Checkout,
            "Branch already exists: {branch}; use acquire without -b"
        );

        let path = &worktree.path;
        ensure!(
            matches_branch_checkout(repo, path, branch).with_context(|| format!(
                "Checking the worktree at {} for branch {branch}",
                path.display()
            ))?,
            "Git lists {} as the checkout for {branch}, but Warm couldn't find that branch there. \
             If you moved the worktree, run git worktree repair from its new location.",
            path.display()
        );

        println!("{}", path.display());
        return Ok(());
    }

    let target = if mode == BranchMode::Create {
        let reference = format!("refs/heads/{branch}");
        ensure!(
            !git_text(
                &repo.source,
                ["for-each-ref", "--format=%(refname)", &reference]
            )?
            .lines()
            .any(|s| s == reference),
            "Branch already exists: {branch}"
        );

        repo.head.clone().context("Create an initial commit")?
    } else {
        git_text(
            &repo.source,
            [
                "rev-parse",
                "--verify",
                &format!("refs/heads/{branch}^{{commit}}"),
            ],
        )?
        .trim_end()
        .parse()?
    };
    assign(repo, &listed, branch, &target, mode)
}

fn assign(
    repo: &Repo,
    listed: &[GitWorktree],
    branch: &str,
    target: &CommitId,
    mode: BranchMode,
) -> Result<()> {
    let keys = ids(&repo.state, "edit-", ".json")?;
    let active = active_sources(repo)?;
    let mut idle = Vec::new();

    for id in &keys {
        let path = checked_checkout_path(repo, id)?;
        if active.contains(&path) {
            continue;
        }

        match read_json(&repo.state.join(format!("{id}.json"))) {
            Ok(Some(Record::Idle { commit })) => idle.push((&commit != target, id, path, commit)),
            Ok(Some(Record::Assigned) | None) => {}
            Err(error) => eprintln!("warm: skipping {}: {error:#}", path.display()),
        }
    }

    idle.sort_by_key(|e| e.0);
    for (reset, id, path, commit) in idle {
        let Ok(worktree) = verified_worktree(repo, &path, listed) else {
            continue;
        };

        if !worktree.is_detached() || worktree.head.as_ref() != Some(&commit) {
            continue;
        }

        let Ok(cfg) = releasable(repo, &path) else {
            continue;
        };

        if reset {
            if tracked_conflict(&path, &cfg, Some(target))?.is_some()
                || git_text(&path, ["ls-tree", "HEAD", "--", "warm.json5"])?
                    != git_text(&path, ["ls-tree", target.as_str(), "--", "warm.json5"])?
            {
                continue;
            }

            for name in cfg.outputs.iter().chain(&cfg.reset_on_revision_change) {
                remove(&resolve(&path, name)?)?;
            }
        }

        let mut args = vec!["switch", "--recurse-submodules", "--no-overwrite-ignore"];
        if mode == BranchMode::Create {
            args.extend(["-c", branch, target.as_str()]);
        } else {
            args.push(branch);
        }

        git_text(&path, args)?;
        write_json(&repo.state.join(format!("{id}.json")), &Record::Assigned)?;
        println!("{}", path.display());

        return Ok(());
    }

    for n in 1_u32.. {
        let id = format!("edit-{n}");
        let path = checked_checkout_path(repo, &id)?;
        if keys.contains(&id) || path.try_exists()? || listed.iter().any(|t| t.path == path) {
            continue;
        }

        create_private_dir(&repo.pool)?;
        let mut command = git(&repo.source)?;
        command.args(["worktree", "add"]);

        let revision = if mode == BranchMode::Create {
            command.args(["-b", branch]);
            target.as_str()
        } else {
            branch
        };
        output(command.arg(&path).arg(revision))?;
        write_json(&repo.state.join(format!("{id}.json")), &Record::Assigned)?;
        if let Err(error) =
            Config::load(repo).and_then(|config| config.restore_editing(repo, &path))
        {
            if error.is::<crate::filesystem::cloning::CloneUnsupported>() {
                return Err(error).with_context(|| {
                    format!(
                        "Created {branch} checkout at {}, but could not restore its cache",
                        path.display()
                    )
                });
            }
            eprintln!("warm: skipped cache snapshot: {error:#}");
        }

        println!("{}", path.display());
        return Ok(());
    }

    bail!("No editing worktree number is available")
}

fn matches_branch_checkout(repo: &Repo, path: &Path, branch: &str) -> Result<bool> {
    let checkout = match path.canonicalize() {
        Ok(checkout) => checkout,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };

    Ok(
        git_path(path, "--show-toplevel")?.canonicalize()? == checkout
            && git_path(path, "--git-common-dir")?.canonicalize()? == repo.common
            && git_text(path, ["branch", "--show-current"])?.strip_suffix('\n') == Some(branch),
    )
}

/// Returns an assigned editing worktree to the pool for reuse.
///
/// # Errors
///
/// Returns an error if the checkout has work to preserve, is in use or cannot be released safely.
pub fn release(pool: &mut crate::pool::LockedPool, branch: Option<&str>) -> Result<()> {
    let repo = &pool.repo;
    let listed = list_worktrees(&repo.source)?;
    let path = if let Some(branch) = branch {
        &listed
            .iter()
            .find(|worktree| worktree.branch_name() == Some(branch))
            .context("Release requires a managed editing worktree")?
            .path
    } else {
        &repo.source
    };

    let keys = ids(&repo.state, "edit-", ".json")?;
    let id = keys
        .iter()
        .find(|id| repo.pool.join(id) == *path)
        .context("Release requires a managed editing worktree")?;
    checked_checkout_path(repo, id)?;
    ensure!(
        !active_sources(repo)?.contains(path),
        "A managed build is using {}",
        path.display()
    );

    let worktree = verified_worktree(repo, path, &listed)?;
    let record = repo.state.join(format!("{id}.json"));

    if let Some(Record::Idle { commit }) = read_json(&record)?
        && worktree.is_detached()
        && worktree.head.as_ref() == Some(&commit)
    {
        return Ok(());
    }
    ensure!(
        worktree.branch_name().is_some(),
        "Attach your work to a branch before release"
    );

    releasable(repo, path)?;
    let commit = worktree.head.as_ref().context("Create an initial commit")?;

    write_json(
        &record,
        &Record::Idle {
            commit: commit.clone(),
        },
    )?;
    git_text(path, ["switch", "--detach", commit.as_str()])?;

    Ok(())
}

/// Checks the recorded assignment against the worktree registered with Git.
///
/// # Errors
///
/// Returns an error if the recorded state and the worktree disagree.
pub(super) fn status(repo: &Repo, id: &str, listed: &[GitWorktree]) -> Result<Status> {
    let path = checked_checkout_path(repo, id)?;
    let Some(Record::Idle { commit }) = read_json(&repo.state.join(format!("{id}.json")))? else {
        return Ok(Status::Assigned);
    };
    let worktree = verified_worktree(repo, &path, listed)?;
    if worktree.is_detached() && worktree.head.as_ref() == Some(&commit) {
        releasable(repo, &path)?;
        Ok(Status::Idle)
    } else {
        Ok(Status::Assigned)
    }
}

/// Returns source worktrees used by queued or active builds.
///
/// # Errors
///
/// Returns an error if a job record, checkout lock or process group cannot be checked.
pub(super) fn active_sources(repo: &Repo) -> Result<HashSet<PathBuf>> {
    let mut active: HashSet<_> = queued_jobs(repo)?
        .into_iter()
        .map(|job| job.source)
        .collect();
    for id in ids(&repo.state, "build-", ".job")? {
        if let Some(job) = read_job(&repo.state.join(format!("{id}.job")))?
            && (file_lock::try_acquire(&repo.state.join(format!("{id}.lock")))?.is_none()
                || process_group_is_running(job.group)?)
        {
            active.insert(job.source);
        }
    }

    Ok(active)
}
