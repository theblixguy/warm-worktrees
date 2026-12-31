use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use crate::repo::worktrees::GitWorktree;
use crate::repo::{Checkout, Repo};

/// Builds the pool path for a checkout ID and checks its location for symlinks.
///
/// # Errors
///
/// Returns an error if the checkout, pool or pool parent is a symlink or cannot be inspected.
pub(super) fn checked_checkout_path(repo: &Repo, id: impl AsRef<Path>) -> Result<PathBuf> {
    let path = repo.pool.join(id);
    for parent in [
        &path,
        &repo.pool,
        repo.pool.parent().context("missing pool parent")?,
    ] {
        ensure!(
            !crate::filesystem::metadata(parent)?.is_some_and(|entry| entry.is_symlink()),
            "Unexpected symbolic link at {}",
            parent.display()
        );
    }

    Ok(path)
}

/// Verifies that an unlocked worktree and its Git registration belong to this repository.
///
/// # Errors
///
/// Returns an error if the directory, revision or registration cannot be verified.
pub(super) fn verified_worktree<'a>(
    repo: &Repo,
    path: &Path,
    listed: &'a [GitWorktree],
) -> Result<&'a GitWorktree> {
    let entry = listed
        .iter()
        .find(|t| t.path == path && t.lock.is_none() && t.head.is_some() && path.is_dir())
        .with_context(|| format!("Missing or locked managed worktree: {}", path.display()))?;
    let checkout = Checkout::discover(path)?;
    ensure!(
        checkout.common == repo.common,
        "Worktree belongs to a different repository: {}",
        path.display()
    );

    let admin = checkout.admin;
    ensure!(
        admin.parent() == Some(repo.common.join("worktrees").as_path()),
        "Invalid worktree registration: {}",
        path.display()
    );

    let link = fs::read_to_string(admin.join("gitdir"))?;
    let back = admin.join(link.trim_suffix('\n')).canonicalize()?;
    ensure!(
        back == path.join(".git"),
        "Worktree registration points to a different checkout: {}",
        path.display()
    );

    Ok(entry)
}

/// Explains which branch or Git lock prevents reuse, or returns `None` for an unlocked
/// detached worktree.
pub(super) fn reuse_blocker(worktree: &GitWorktree) -> Option<String> {
    if let Some(lock) = &worktree.lock {
        return Some(match &lock.reason {
            Some(reason) => format!("Git worktree lock: {reason}"),
            None => "Git worktree lock".to_owned(),
        });
    }

    if worktree.is_detached() {
        None
    } else {
        Some(format!(
            "Branch checked out: {}",
            worktree.branch_name().unwrap_or("(unknown)")
        ))
    }
}
