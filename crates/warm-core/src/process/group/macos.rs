use rustix::io::Errno;
use rustix::process::{Pid, getpgid, test_kill_process_group};
use std::io;

// macOS returns EPERM for both inaccessible groups and groups containing only zombies.
pub(super) fn has_live_members(group: Pid) -> io::Result<bool> {
    let mut members = group_members(group)?;
    for &pid in &members {
        // getpgid excludes zombies even while the group lists them.
        match getpgid(Pid::from_raw(pid)) {
            Err(Errno::SRCH) => {}
            Ok(_) | Err(Errno::PERM) => return Ok(true),
            Err(error) => return Err(error.into()),
        }
    }

    // A member could have forked before it exited.
    let current = group_members(group)?;
    if current.is_empty() {
        // libproc also returns zero when it cannot list the group.
        return Ok(test_kill_process_group(group) != Err(Errno::SRCH));
    }
    members.sort_unstable();
    Ok(current
        .iter()
        .any(|pid| members.binary_search(pid).is_err()))
}

fn group_members(group: Pid) -> io::Result<Vec<libc::pid_t>> {
    let mut pids = vec![0; 16];
    loop {
        let bytes = i32::try_from(size_of_val(pids.as_slice())).map_err(io::Error::other)?;
        // SAFETY: The buffer holds the stated number of writable bytes for the call.
        let count =
            unsafe { libc::proc_listpgrppids(group.as_raw_pid(), pids.as_mut_ptr().cast(), bytes) };
        let count = usize::try_from(count).map_err(|_| io::Error::last_os_error())?;
        if count < pids.len() {
            pids.truncate(count);
            return Ok(pids);
        }
        pids.resize(pids.len() * 2, 0);
    }
}

#[test]
fn a_live_member_keeps_the_group_busy_after_the_leader_exits() {
    use rustix::process::{WaitId, WaitIdOptions, waitid};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let mut leader = Command::new("cat")
        .stdin(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let group = Pid::from_child(&leader);
    let mut member = Command::new("cat")
        .stdin(Stdio::piped())
        .process_group(group.as_raw_pid())
        .spawn()
        .unwrap();
    drop(leader.stdin.take());
    waitid(
        WaitId::Pid(group),
        WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
    )
    .unwrap();

    let busy = has_live_members(group);
    member.wait().unwrap();
    leader.wait().unwrap();
    assert!(busy.unwrap());
}
