use super::compiler::{Identity, Installation};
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
use warm_core::{process::send_signal, repo::clear_repository_git_env};

const MAX_SETTINGS_BYTES: usize = 4 * 1024 * 1024;

// TypeScript can replace Node with the native compiler before buffered writes reach stdout.
const REPORT_RUNTIME: &str = concat!(
    "--import=\"data:text/javascript,",
    "import { writeFileSync } from 'node:fs'; ",
    "delete process.env.NODE_OPTIONS; ",
    "const nul = String.fromCharCode(0); ",
    "writeFileSync(1, process.platform + '-' + process.arch + nul + process.execPath + nul);\"",
);

pub(super) struct Inspection {
    pub(super) settings: Result<Value>,
    pub(super) identity: Option<Identity>,
}

impl Installation {
    pub(super) fn inspect(
        self,
        cwd: &Path,
        args: &[String],
        env: &BTreeMap<String, String>,
    ) -> Inspection {
        let deadline = Instant::now() + Duration::from_secs(3);
        let command = || {
            let mut command = Command::new(&self.path);
            command.args(args).arg("--showConfig");
            command
        };
        let mut output = Vec::new();
        if let Some(identity) = self.identity
            && identity.has_stock_entry()
            && let Ok(path_limit) = usize::try_from(libc::PATH_MAX)
        {
            let mut probe = command();
            probe.env("NODE_OPTIONS", REPORT_RUNTIME);
            let limit = MAX_SETTINGS_BYTES + path_limit + identity.platform.len() + 2;
            let result = capture(probe, cwd, env, &mut output, limit, deadline);
            if let Some((platform, runtime, settings)) = runtime_report(&output)
                && identity.platform.as_bytes() == platform
                && identity.runtime.as_os_str().as_encoded_bytes() == runtime
            {
                return Inspection {
                    settings: result.and_then(|()| parse_settings(settings)),
                    identity: Some(identity),
                };
            }
            // A launcher can change the compiler options when NODE_OPTIONS is set.
            output.clear();
        }

        let result = capture(
            command(),
            cwd,
            env,
            &mut output,
            MAX_SETTINGS_BYTES,
            deadline,
        );
        Inspection {
            settings: result.and_then(|()| parse_settings(&output)),
            identity: None,
        }
    }
}

fn runtime_report(output: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let (platform, rest) = output.split_once(|byte| *byte == 0)?;
    let (runtime, settings) = rest.split_once(|byte| *byte == 0)?;
    Some((platform, runtime, settings))
}

fn parse_settings(bytes: &[u8]) -> Result<Value> {
    ensure!(
        bytes.len() <= MAX_SETTINGS_BYTES,
        "Compiler settings too large"
    );
    Ok(serde_json::from_slice(bytes)?)
}

fn capture(
    mut command: Command,
    cwd: &Path,
    env: &BTreeMap<String, String>,
    output: &mut Vec<u8>,
    limit: usize,
    deadline: Instant,
) -> Result<()> {
    ensure!(Instant::now() < deadline, "Compiler inspection timed out");
    let (stdout, writer) = io::pipe()?;
    clear_repository_git_env(&mut command)?;

    #[cfg(feature = "instrumentation")]
    if command.get_args().any(|arg| arg == "--showConfig") {
        super::counts::INSPECTIONS.update(|count| count + 1);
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

    let result = read_settings(stdout, deadline, output, limit);

    if result.is_err() {
        let _ = send_signal(child.id(), Signal::KILL);
        let _ = child.wait();
    }

    result?;
    wait_for_compiler(&mut child, deadline)
}

fn read_settings(
    mut stdout: PipeReader,
    deadline: Instant,
    data: &mut Vec<u8>,
    limit: usize,
) -> Result<()> {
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
            return Ok(());
        }
        ensure!(data.len() + count <= limit, "Compiler settings too large");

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
            let _ = send_signal(child.id(), Signal::KILL);
            let _ = child.wait();
            anyhow::bail!("Compiler inspection timed out");
        }

        thread::sleep(Duration::from_millis(10));
    }
}
