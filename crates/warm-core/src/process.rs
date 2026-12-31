mod diagnostic_pipe;
mod diagnostics;
pub(crate) mod group;
mod signals;

use crate::{
    config::Remarks,
    pool::Lease,
    repo::{Repo, clear_repository_git_env},
};
use anyhow::{Context, Result, bail, ensure};
use diagnostic_pipe::DiagnosticPipe;
pub use group::send_signal;
use rustix::process::Signal;
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGTERM},
    iterator::Signals,
};
use signals::ForwardSignals;
pub(crate) use signals::ManagedSignals;
use std::os::fd::AsFd;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, IsTerminal, Read, Write},
    os::unix::process::{CommandExt, ExitStatusExt},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
};

type Reader = thread::JoinHandle<io::Result<(usize, usize)>>;

/// A child command's exit code and the cache remarks observed in its output.
pub(crate) struct Execution {
    pub(crate) code: i32,
    pub(crate) hits: usize,
    pub(crate) misses: usize,
}

/// The checkout lease, environment and output settings for a managed child process.
pub(crate) struct Run<'a> {
    pub(crate) signals: &'a ManagedSignals,
    pub(crate) lease: &'a Lease,
    pub(crate) source: &'a Path,
    pub(crate) cwd: &'a Path,
    pub(crate) env: &'a BTreeMap<String, String>,
    pub(crate) log: Option<&'a File>,
    pub(crate) remarks: Option<&'a Remarks>,
}

/// Distinguishes the build's output from messages produced during preparation.
#[derive(Clone, Copy)]
pub(crate) enum Output {
    Build,
    Preparation,
}

impl Run<'_> {
    /// Runs the command under the checkout lease and checks for surviving descendants when the child exits.
    ///
    /// A nonzero exit is returned in the execution result.
    ///
    /// # Errors
    ///
    /// Returns an error if the child cannot be supervised, its diagnostics cannot be forwarded or
    /// descendants outlive it.
    ///
    /// # Panics
    ///
    /// Panics if the argument list has no executable.
    pub(crate) fn execute(&self, argv: &[String], output: Output) -> Result<Execution> {
        let mut cmd = Command::new(&argv[0]);
        clear_repository_git_env(&mut cmd)?;
        cmd.args(&argv[1..])
            .current_dir(self.cwd)
            .envs(self.env)
            .env("PWD", self.cwd);
        if self.log.is_some() {
            cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        } else if matches!(output, Output::Preparation) {
            cmd.stdout(Stdio::from(io::stderr()));
        }

        self.lease.configure_child(&mut cmd)?;
        let (status, workers) = self
            .signals
            .supervise(|signals| self.run_child(cmd, &argv[0], output, signals))?;
        let mut execution = Execution {
            code: self.signals.exit_code(status),
            hits: 0,
            misses: 0,
        };
        for worker in workers.into_iter().flatten() {
            let (hits, misses) = worker
                .join()
                .map_err(|_| anyhow::anyhow!("diagnostic reader panicked"))??;
            execution.hits += hits;
            execution.misses += misses;
        }
        Ok(execution)
    }

    fn run_child(
        &self,
        mut cmd: Command,
        executable: &str,
        output: Output,
        signals: Signals,
    ) -> Result<(ExitStatus, Option<[Reader; 2]>)> {
        let mut child = cmd
            .spawn()
            .with_context(|| format!("starting {executable}"))?;
        let pid = child.id();
        let _signals = ForwardSignals::start(signals, pid, None);
        let result = (|| {
            self.lease.record_process_group(pid)?;
            let (workers, running) = self
                .log
                .map(|log| self.forward_diagnostics(&mut child, output, log))
                .transpose()?
                .unzip();
            let status = child.wait()?;
            drop(running);
            if group::is_running(pid)? {
                bail!(
                    "A build descendant is still running in {}",
                    self.lease.path.display()
                );
            }

            Ok((status, workers))
        })();

        if result.is_err() && child.try_wait()?.is_none() {
            let _ = group::send_signal(pid, Signal::KILL);
            let _ = child.wait();
        }

        result
    }

    fn forward_diagnostics(
        &self,
        child: &mut Child,
        output: Output,
        log: &File,
    ) -> Result<([Reader; 2], io::PipeWriter)> {
        let (finished, running) = io::pipe()?;
        let stdout = child.stdout.take().context("missing build stdout pipe")?;
        let stderr = child.stderr.take().context("missing build stderr pipe")?;
        let destination = match output {
            Output::Build => io::stdout().as_fd().try_clone_to_owned()?,
            Output::Preparation => io::stderr().as_fd().try_clone_to_owned()?,
        };
        let diagnostics = io::stderr().as_fd().try_clone_to_owned()?;
        let pid = child.id();
        Ok((
            [
                self.forward(
                    DiagnosticPipe::new(stdout, finished.try_clone()?),
                    File::from(destination),
                    log,
                    pid,
                )?,
                self.forward(
                    DiagnosticPipe::new(stderr, finished),
                    File::from(diagnostics),
                    log,
                    pid,
                )?,
            ],
            running,
        ))
    }

    fn forward(
        &self,
        input: impl Read + Send + 'static,
        dest: impl Write + Send + 'static,
        log: &File,
        pid: u32,
    ) -> io::Result<Reader> {
        let log = log.try_clone()?;
        let checkout = self.lease.path.clone();
        let source = self.source.to_owned();
        let remarks = self.remarks.cloned();
        Ok(thread::spawn(move || {
            let result =
                diagnostics::forward(input, dest, log, &checkout, &source, remarks.as_ref());
            if result.is_err() {
                let _ = group::send_signal(pid, Signal::KILL);
            }
            result
        }))
    }
}

pub(crate) fn validate_command(argv: &[String]) -> Result<()> {
    ensure!(
        argv.first().is_some_and(|s| !s.is_empty()),
        "Put -- before the build command."
    );
    Ok(())
}

/// Runs the command in the selected worktree and returns its exit code, forwarding terminal
/// signals.
///
/// # Errors
///
/// Returns an error if the command is empty, the environment is invalid or the child
/// cannot start or finish.
pub fn in_place(repo: &Repo, argv: &[String], env: &BTreeMap<String, String>) -> Result<i32> {
    validate_command(argv)?;
    let interactive =
        io::stdin().is_terminal() || io::stdout().is_terminal() || io::stderr().is_terminal();
    let foreground = interactive.then(tempfile::NamedTempFile::new).transpose()?;
    let mut cmd = if let Some(pid) = &foreground {
        let mut cmd = Command::new("/bin/bash");
        cmd.args([
            "-pc",
            r#"set -m; "$@"; exit $?"#,
            "warm",
            "/bin/bash",
            "-pc",
            r#"printf '%s\n' "$$" > "$1"; shift; exec -- "$@""#,
            "warm",
        ])
        .arg(pid.path())
        .args(argv);
        cmd
    } else {
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..]).process_group(0);
        cmd
    };

    if std::env::current_dir()?.canonicalize()? != repo.cwd {
        clear_repository_git_env(&mut cmd)?;
    }

    cmd.current_dir(&repo.cwd).envs(env).env("PWD", &repo.cwd);
    let signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
    let mut child = cmd
        .spawn()
        .with_context(|| format!("starting {}", argv[0]))?;
    let _signals = ForwardSignals::start(
        signals,
        child.id(),
        foreground.as_ref().map(|f| f.path().to_owned()),
    );
    Ok(exit_code(child.wait()?))
}

fn exit_code(s: std::process::ExitStatus) -> i32 {
    s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(0))
}
