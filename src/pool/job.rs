use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::filesystem::read_json;

/// The source, command and process identities recorded for a queued or running build.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Job {
    pub(super) pid: u32,
    pub(super) source: PathBuf,
    pub(super) command: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) group: Option<i32>,
}

/// Checks whether the build recorded at this path still has a live process group.
///
/// # Errors
///
/// Returns an error if the record is invalid or the group cannot be queried.
pub(super) fn job_group_is_running(path: &Path) -> Result<bool> {
    let job = read_job(path)?;
    process_group_is_running(job.and_then(|job| job.group))
}

/// Loads a job record and validates the process IDs, returning `None` for a missing record.
///
/// # Errors
///
/// Returns an error for unreadable or invalid job data.
pub(super) fn read_job(path: &Path) -> Result<Option<Job>> {
    let job = read_json::<Job>(path)?;
    if let Some(job) = &job {
        ensure!(
            job.pid > 0
                && job.command.first().is_some_and(|c| !c.is_empty())
                && job.group.is_none_or(|g| g > 1),
            "Invalid pid, group or command at {}",
            path.display()
        );
    }

    Ok(job)
}

/// Checks whether a recorded process group is running. An absent group yields `false`.
///
/// # Errors
///
/// Returns an error for an invalid group number or a failed process query.
pub(super) fn process_group_is_running(group: Option<i32>) -> Result<bool> {
    let Some(group) = group else { return Ok(false) };
    Ok(crate::process::group::is_running(u32::try_from(group)?)?)
}
