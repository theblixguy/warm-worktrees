use crate::repo::relative_path;
use anyhow::{Context, Result, ensure};
use clap::Args;
use std::{path::PathBuf, time::Duration};

/// A parsed build invocation with its working directory and execution mode.
#[derive(Debug)]
pub(crate) struct Build {
    pub(crate) command: Vec<String>,
    pub(crate) from: Option<PathBuf>,
    pub(crate) mode: Mode,
}

/// Selects the source worktree or a Warm-managed checkout for the build.
#[derive(Debug)]
pub(crate) enum Mode {
    InPlace,
    Managed(Options),
}

/// Controls whether Warm captures a log or connects the build directly to the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Logging {
    Raw,
    Capture,
}

/// Checkout selection, logging and output delivery settings for a managed build.
#[derive(Debug)]
pub(crate) struct Options {
    pub(crate) pool_size: Option<u32>,
    pub(crate) wait: Duration,
    pub(crate) outputs: Vec<PathBuf>,
    pub(crate) symbols: Vec<PathBuf>,
    pub(crate) logging: Logging,
    pub(crate) write_back: bool,
}

/// Command-line arguments for a managed or in-place build.
#[derive(Args)]
pub(crate) struct RunArgs {
    #[arg(
        long,
        value_name = "directory",
        help = "Run from this checkout or subdirectory."
    )]
    from: Option<String>,
    #[arg(long, conflicts_with_all = ["pool_size", "wait", "no_wait", "output", "symbols", "write_back"], help = "Run directly in the selected worktree with the project's cache environment.")]
    in_place: bool,
    #[arg(long, value_name = "count", value_parser = clap::value_parser!(u32).range(1..=128), help = "Set the repository pool size for this run.")]
    pool_size: Option<u32>,
    #[command(flatten)]
    waiting: WaitArgs,
    #[arg(
        long,
        value_name = "path",
        help = "Return this product to the worktree. Repeat for multiple products."
    )]
    output: Vec<String>,
    #[arg(
        long,
        value_name = "binary",
        help = "Return a macOS product and its dSYM. Repeat for multiple binaries."
    )]
    symbols: Vec<String>,
    #[arg(long, help = "Pass process output through unchanged.")]
    raw: bool,
    #[arg(
        long,
        help = "Return source changes made by the command to the worktree."
    )]
    write_back: bool,
    #[arg(last = true, num_args = 1.., value_name = "command")]
    command: Vec<String>,
}

#[derive(Args)]
struct WaitArgs {
    #[arg(
        long,
        value_name = "seconds",
        conflicts_with = "no_wait",
        help = "Maximum time to wait for a build checkout."
    )]
    wait: Option<String>,
    #[arg(long, help = "Fail when no build checkout is available.")]
    no_wait: bool,
}

impl WaitArgs {
    fn timeout(&self) -> Result<Duration> {
        if self.no_wait {
            return Ok(Duration::ZERO);
        }
        let seconds = self
            .wait
            .as_ref()
            .map_or(Ok(3600.0), |s| s.parse::<f64>())?;
        Duration::try_from_secs_f64(seconds).context("Expected a non-negative number.")
    }
}

impl TryFrom<RunArgs> for Build {
    type Error = anyhow::Error;

    /// Reads the build command and its execution settings from the parsed arguments.
    ///
    /// # Errors
    ///
    /// Returns an error for a missing command, invalid build options or unsupported symbol
    /// generation.
    fn try_from(args: RunArgs) -> Result<Self> {
        let command = args.command;
        ensure!(
            cfg!(target_os = "macos") || args.symbols.is_empty(),
            "--symbols requires the Xcode command line tools on macOS"
        );
        ensure!(
            command.first().is_some_and(|s| !s.is_empty()),
            "Put -- before the build command."
        );

        let paths = |values: &[String]| {
            values
                .iter()
                .map(|s| Ok(PathBuf::from(relative_path(s)?)))
                .collect::<Result<Vec<_>>>()
        };

        let mode = if args.in_place {
            Mode::InPlace
        } else {
            Mode::Managed(Options {
                pool_size: args.pool_size,
                wait: args.waiting.timeout()?,
                outputs: paths(&args.output)?,
                symbols: paths(&args.symbols)?,
                logging: if args.raw {
                    Logging::Raw
                } else {
                    Logging::Capture
                },
                write_back: args.write_back,
            })
        };
        Ok(Self {
            command,
            from: args.from.map(PathBuf::from),
            mode,
        })
    }
}
