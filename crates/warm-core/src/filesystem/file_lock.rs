//! Advisory file locks shared by Warm processes. Dropping the file releases the lock.

use std::fs::{File, OpenOptions, TryLockError};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};

/// Controls whether other processes can hold the same lock at the same time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    /// Allows other shared holders.
    Shared,
    /// Requires all other holders to release the lock.
    Exclusive,
}

/// Waits until the requested lock is available, creating the file if needed.
///
/// # Errors
///
/// Returns an error if the file cannot be opened or locked.
pub(crate) fn acquire(path: &Path, access: Access) -> Result<File> {
    let file = open_lock_file(path)?;
    match access {
        Access::Shared => file.lock_shared(),
        Access::Exclusive => file.lock(),
    }
    .with_context(|| path.display().to_string())?;

    Ok(file)
}

/// Tries to take an exclusive lock and returns `None` if another process holds it.
///
/// # Errors
///
/// Returns an error if the file cannot be opened or the system rejects the lock request.
pub(crate) fn try_acquire(path: &Path) -> Result<Option<File>> {
    let file = open_lock_file(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error).with_context(|| path.display().to_string()),
    }
}

/// Tries to take an exclusive lock immediately and waits up to the deadline if it is busy.
///
/// # Errors
///
/// Returns an error if the file cannot be opened or locked, or the wait times out.
pub(crate) fn acquire_until(path: &Path, deadline: Instant) -> Result<File> {
    let mut pause = Duration::from_millis(4);
    loop {
        if let Some(file) = try_acquire(path)? {
            return Ok(file);
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        ensure!(
            !remaining.is_zero(),
            "Timed out waiting for {}",
            path.display()
        );

        thread::sleep(remaining.min(pause));
        pause = (pause * 2).min(Duration::from_millis(75));
    }
}

fn open_lock_file(path: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| path.display().to_string())
}
