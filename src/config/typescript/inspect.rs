use super::compiler::{Identity, Installation};
use crate::{process::group, repo::clear_repository_git_env};
use anyhow::{Context, Result, ensure};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
    process::Signal,
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io::{self, ErrorKind, PipeReader, Read},
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

impl Installation {
    pub(super) fn inspect(
        &self,
        cwd: &Path,
        args: &[String],
        env: &BTreeMap<String, String>,
    ) -> Result<Value> {
        let mut command = Command::new(&self.path);
        command.args(args).arg("--showConfig");
        read_json(command, cwd, env)
    }
}

impl Identity {
    pub(super) fn verified(&self, cwd: &Path, env: &BTreeMap<String, String>) -> bool {
        self.matches_release() && self.uses_direct_node(cwd, env)
    }

    fn uses_direct_node(&self, cwd: &Path, env: &BTreeMap<String, String>) -> bool {
        let mut command = Command::new(&self.node);
        command.args([
            "--print",
            "JSON.stringify([process.execPath, process.platform + '-' + process.arch])",
        ]);
        let Ok(runtime) = read_json(command, cwd, env) else {
            return false;
        };
        runtime == serde_json::json!([self.runtime, self.platform])
    }
}

fn read_json(mut command: Command, cwd: &Path, env: &BTreeMap<String, String>) -> Result<Value> {
    let (stdout, writer) = io::pipe()?;
    clear_repository_git_env(&mut command)?;

    #[cfg(test)]
    if command.get_args().any(|arg| arg == "--showConfig") {
        super::tests::INSPECTIONS.update(|count| count + 1);
    }
    let mut child = command
        .current_dir(cwd)
        .envs(env)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(Stdio::null())
        .spawn()?;

    drop(command);

    let deadline = Instant::now() + Duration::from_secs(3);
    let bytes = read_settings(stdout, deadline);

    if bytes.is_err() {
        let _ = group::send_signal(child.id(), Signal::KILL);
        let _ = child.wait();
    }

    let bytes = bytes?;
    wait_for_compiler(&mut child, deadline)?;

    Ok(serde_json::from_slice(&bytes)?)
}

fn read_settings(mut stdout: PipeReader, deadline: Instant) -> Result<Vec<u8>> {
    const MAX_BYTES: usize = 4 * 1024 * 1024;

    let mut data = Vec::new();
    let mut chunk = [0; 8192];

    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .context("Compiler inspection timed out")?;
        let timeout = Timespec::try_from(remaining)?;
        match poll(&mut [PollFd::new(&stdout, PollFlags::IN)], Some(&timeout)) {
            Ok(0) => anyhow::bail!("Compiler inspection timed out"),
            Ok(_) => {}
            Err(Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        }

        let count = match stdout.read(&mut chunk) {
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        if count == 0 {
            return Ok(data);
        }
        ensure!(
            data.len() + count <= MAX_BYTES,
            "Compiler settings too large"
        );

        data.extend_from_slice(&chunk[..count]);
    }
}

fn wait_for_compiler(child: &mut Child, deadline: Instant) -> Result<()> {
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "tsc --showConfig failed with {status}");
            return Ok(());
        }

        if Instant::now() >= deadline {
            let _ = group::send_signal(child.id(), Signal::KILL);
            let _ = child.wait();
            anyhow::bail!("Compiler inspection timed out");
        }

        thread::sleep(Duration::from_millis(10));
    }
}
