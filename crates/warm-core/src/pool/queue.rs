use std::fs::{self, File};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use uuid::Uuid;

use super::job::{Job, read_job};
use crate::filesystem::{file_lock, remove, write_json};
use crate::repo::Repo;

#[derive(Clone, Copy)]
enum QueueRead {
    First,
    All,
}

/// A build's place in the repository queue, held until the ticket is dropped.
pub(super) struct Ticket {
    path: PathBuf,
    _lock: File,
}

impl Ticket {
    /// Registers a waiting build and returns the ticket that keeps its place in the queue.
    ///
    /// # Errors
    ///
    /// Returns an error if Warm cannot create and lock the queue entry.
    pub(super) fn enqueue(repo: &Repo, job: &Job) -> Result<Self> {
        let queued_at_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
        let path = repo
            .state
            .join(format!("queue-{queued_at_ms}-{}.json", Uuid::new_v4()));
        write_json(&path, job)?;
        let lock = file_lock::try_acquire(&path)?.context("Could not own the new build request")?;
        Ok(Self { path, _lock: lock })
    }

    /// Checks whether this ticket is first in line, clearing abandoned tickets ahead of it.
    ///
    /// # Errors
    ///
    /// Returns an error if the queue cannot be inspected or cleaned.
    pub(super) fn is_first(&self, repo: &Repo) -> Result<bool> {
        Ok(read_queue_and_remove_abandoned(repo, QueueRead::First)?
            .first()
            .is_some_and(|(path, _)| *path == self.path))
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Lists waiting builds in queue order and removes abandoned entries.
///
/// # Errors
///
/// Returns an error if Warm cannot read the queue or clear an abandoned entry.
pub(super) fn queued_jobs(repo: &Repo) -> Result<Vec<Job>> {
    Ok(read_queue_and_remove_abandoned(repo, QueueRead::All)?
        .into_iter()
        .map(|(_, job)| job)
        .collect())
}

fn read_queue_and_remove_abandoned(repo: &Repo, mode: QueueRead) -> Result<Vec<(PathBuf, Job)>> {
    let mut tickets = vec![];
    for entry in fs::read_dir(&repo.state)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("queue-") && name.ends_with(".json") {
            tickets.push(entry.path());
        }
    }

    tickets.sort();
    let mut active = vec![];

    for path in tickets {
        if let Some(_abandoned) = file_lock::try_acquire(&path)? {
            remove(&path)?;
        } else if let Some(job) = read_job(&path)? {
            active.push((path, job));
            if matches!(mode, QueueRead::First) {
                break;
            }
        }
    }

    Ok(active)
}
