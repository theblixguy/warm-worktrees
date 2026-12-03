use super::BuildCheckoutId;
use std::fs::{self, File};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, ensure};
use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, UTIME_NOW, utimensat};
use rustix::io::{FdFlags, fcntl_setfd};

use super::checkout::{checked_checkout_path, verified_worktree};
use super::job::{Job, job_group_is_running};
use crate::filesystem::{create_private_dir, file_lock, write_json};
use crate::repo::worktrees::{GitWorktree, list_worktrees};
use crate::repo::{Repo, git_text};

/// Holds the checkout and machine permit for the duration of a build.
pub(crate) struct Lease {
    pub(crate) path: PathBuf,
    pub(crate) id: BuildCheckoutId,
    pub(crate) created: bool,
    locks: [File; 2],
    records: [PathBuf; 2],
    marker: PathBuf,
    job: Job,
}

impl Lease {
    /// Takes ownership of the checkout and permit locks and records the build against both.
    ///
    /// # Errors
    ///
    /// Returns an error if the checkout cannot be inspected or a job record cannot be written.
    pub(super) fn record(
        repo: &Repo,
        id: BuildCheckoutId,
        path: PathBuf,
        locks: [File; 2],
        records: [PathBuf; 2],
        job: &Job,
    ) -> Result<Self> {
        let lease = Self {
            created: !path.try_exists()?,
            marker: repo.state.join(format!("{id}.owned")),
            id,
            path,
            locks,
            records,
            job: job.clone(),
        };
        for record in &lease.records {
            write_json(record, job)?;
        }
        Ok(lease)
    }

    /// Creates a detached worktree for a new lease or verifies the existing checkout before reuse.
    ///
    /// # Errors
    ///
    /// Returns an error if ownership, registration or cloning requirements cannot be verified.
    pub(super) fn open_checkout(
        &self,
        repo: &Repo,
        listed: &[GitWorktree],
        head: &str,
    ) -> Result<()> {
        let path = &self.path;
        crate::mirror::clear_export_staging(repo, path)?;
        if self.created {
            create_private_dir(&repo.pool)?;
            repo.require_cloning_to(&repo.pool)?;
            ensure!(
                !path.try_exists()?,
                "A directory appeared at {}",
                path.display()
            );

            if listed.iter().any(|worktree| worktree.path == *path) {
                ensure!(
                    self.marker.is_file(),
                    "Refusing to use an unregistered worktree: {}",
                    path.display()
                );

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

            write_json(&self.marker, &true)?;
            git_text(
                &repo.source,
                [
                    "worktree",
                    "add",
                    "--detach",
                    "--no-checkout",
                    path.to_str().context("invalid worktree path")?,
                    head,
                ],
            )?;
            verified_worktree(repo, path, &list_worktrees(&repo.source)?)?;
        } else {
            ensure!(
                self.marker.is_file(),
                "Refusing to use an unregistered directory: {}",
                path.display()
            );
            ensure!(
                verified_worktree(repo, path, listed)?.is_detached(),
                "Build checkout has a branch checked out: {}",
                path.display()
            );
            repo.require_cloning_to(path)?;
        }

        Ok(())
    }

    /// Updates the timestamp used to select idle checkouts for pruning.
    ///
    /// # Errors
    ///
    /// Returns an error if the ownership marker cannot be updated.
    pub(crate) fn mark_used(&self) -> Result<()> {
        let now = Timespec {
            tv_sec: 0,
            tv_nsec: UTIME_NOW,
        };
        let times = Timestamps {
            last_access: now,
            last_modification: now,
        };
        utimensat(CWD, &self.marker, &times, AtFlags::SYMLINK_NOFOLLOW)
            .with_context(|| format!("updating {}", self.marker.display()))
    }

    /// Configures the child to inherit both locks and run in its own process group.
    ///
    /// # Errors
    ///
    /// Returns an error if either lock descriptor cannot be duplicated.
    pub(crate) fn configure_child(&self, command: &mut Command) -> Result<()> {
        let descriptors = [
            OwnedFd::from(self.locks[0].try_clone()?),
            OwnedFd::from(self.locks[1].try_clone()?),
        ];

        command.process_group(0);
        // SAFETY: The child only calls fcntl on descriptors held by the closure.
        unsafe {
            command.pre_exec(move || inherit_locks(&descriptors));
        }

        Ok(())
    }

    /// Records the child group so Warm can recognise a build that outlives its parent.
    ///
    /// # Errors
    ///
    /// Returns an error if the group ID is invalid or either job record cannot be written.
    pub(crate) fn record_process_group(&self, pid: u32) -> Result<()> {
        let job = Job {
            group: Some(i32::try_from(pid)?),
            ..self.job.clone()
        };
        for path in &self.records {
            write_json(path, &job)?;
        }

        Ok(())
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        for path in &self.records {
            if matches!(job_group_is_running(path), Ok(false)) {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// Checks whether a build still owns the checkout whose caches would be saved.
///
/// # Errors
///
/// Returns an error if the checkout is busy or its ownership cannot be established.
pub(crate) fn ensure_can_save_caches(repo: &Repo) -> Result<()> {
    for id in BuildCheckoutId::owned(repo)? {
        if checked_checkout_path(repo, &id)? == repo.source {
            ensure!(
                file_lock::try_acquire(&repo.state.join(format!("{id}.lock")))?.is_some()
                    && !job_group_is_running(&repo.state.join(format!("{id}.job")))?,
                "Wait for the current build to finish before saving caches from its checkout"
            );
        }
    }

    Ok(())
}

fn inherit_locks(descriptors: &[OwnedFd]) -> io::Result<()> {
    for fd in descriptors {
        fcntl_setfd(fd, FdFlags::empty())?;
    }

    Ok(())
}
