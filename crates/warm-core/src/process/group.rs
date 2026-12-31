//! Unix process groups used to supervise a build and its descendants.

#[cfg(target_os = "macos")]
mod macos;

use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};
use std::io;

/// Sends a signal to a build and its descendants.
///
/// # Errors
///
/// Returns an error if the group ID is invalid or the system cannot deliver the signal.
pub fn send_signal(pid: u32, signal: Signal) -> io::Result<()> {
    Ok(kill_process_group(child_group_id(pid)?, signal)?)
}

pub(crate) fn is_running(pid: u32) -> io::Result<bool> {
    let group = child_group_id(pid)?;
    match test_kill_process_group(group) {
        Ok(()) => Ok(true),
        Err(Errno::SRCH) => Ok(false),
        #[cfg(target_os = "macos")]
        Err(Errno::PERM) => macos::has_live_members(group),
        #[cfg(not(target_os = "macos"))]
        Err(Errno::PERM) => Ok(true),
        Err(error) => Err(error.into()),
    }
}

fn child_group_id(pid: u32) -> io::Result<Pid> {
    Pid::from_raw(i32::try_from(pid).map_err(io::Error::other)?)
        .filter(|pid| !pid.is_init())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid child process group"))
}
