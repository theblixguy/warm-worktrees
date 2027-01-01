mod build;
mod catalogue;

pub(crate) use build::{Build, Mode};
pub(crate) use catalogue::catalogue;
use clap::{Args, Command, Subcommand};
use std::ffi::OsString;

use crate::command::{CheckoutCommand, PoolCommand};
use warm_core::Format;

/// A Warm command and the arguments Clap validated for it.
#[derive(Subcommand)]
#[command(about = "Reuse build checkouts across Git worktrees.")]
pub(crate) enum Action {
    #[command(about = "Run a command in a build checkout or your own worktree.")]
    Run(build::RunArgs),
    #[command(
        subcommand,
        about = "Create and manage Git worktrees.",
        after_help = "Warm handles add and passes other worktree commands directly to Git."
    )]
    Worktree(WorktreeCommand),
    #[command(about = "Show timings and reuse for the last build.")]
    Explain(OutputArgs),
    #[command(about = "Show the ten most recent builds and their logs.")]
    History(OutputArgs),
    #[command(flatten)]
    Checkout(CheckoutCommand),
    #[command(
        subcommand,
        arg_required_else_help = false,
        about = "Manage saved build caches."
    )]
    Cache(CacheCommand),
    #[command(about = "Print the compiler cache directory for this repository.")]
    CachePath,
    #[command(about = "Show changes to verification files since a Git revision.")]
    Review {
        #[arg(
            long,
            value_name = "revision",
            help = "Compare the worktree with this commit, branch or tag."
        )]
        base: String,
        #[arg(value_name = "paths...", num_args = 0..)]
        paths: Vec<String>,
    },
    #[command(
        subcommand,
        arg_required_else_help = false,
        about = "Inspect and remove build checkouts."
    )]
    Pool(PoolCommand),
    #[command(about = "List commands and their purpose.")]
    Commands(OutputArgs),
}

#[derive(Subcommand)]
pub(crate) enum WorktreeCommand {
    #[command(
        about = "Clone matching files and restore the project's selected caches.",
        after_help = "Use Git 2.98 or later with core.useNanosec=true in every client. The Git build and filesystem must support nanosecond timestamps.",
        override_usage = "warm worktree add [-b <branch>] <path> [<revision>]"
    )]
    Add {
        #[arg(short = 'b', help = "Create a branch at the selected revision.")]
        branch: Option<String>,
        path: std::path::PathBuf,
        revision: Option<String>,
    },
}

/// Operations on saved build caches.
#[derive(Subcommand)]
pub(crate) enum CacheCommand {
    #[command(about = "Save the caches listed in copyToNewCheckouts for use in other checkouts.")]
    Save,
}

/// Selects how to display a report.
#[derive(Args)]
pub(crate) struct OutputArgs {
    #[arg(long, help = "Print JSON.")]
    json: bool,
}

impl OutputArgs {
    /// Returns the format selected on the command line.
    pub(crate) fn format(self) -> Format {
        if self.json {
            Format::Json
        } else {
            Format::Text
        }
    }
}

pub(crate) fn git_args(args: &[OsString]) -> Option<&[OsString]> {
    match args {
        [command, rest @ ..] if command == "git" => Some(rest),
        [command, ..] if command == "clone" => Some(args),
        [command, verb, ..]
            if command == "worktree" && verb != "add" && verb != "-h" && verb != "--help" =>
        {
            Some(args)
        }
        _ => None,
    }
}

/// Builds the command definitions shared by the argument parser and command catalogue.
pub(crate) fn program() -> Command {
    Action::augment_subcommands(
        Command::new("warm")
            .version(env!("CARGO_PKG_VERSION"))
            .disable_help_subcommand(true)
            .subcommand(
                Command::new("clone")
                    .about("Clone a repository with Git.")
                    .override_usage("warm clone [args...]"),
            )
            .subcommand(
                Command::new("git")
                    .about("Pass a command directly to Git.")
                    .override_usage("warm git [args...]"),
            ),
    )
}

#[test]
fn run_preserves_fractional_wait_times() {
    use clap::FromArgMatches;
    use std::time::Duration;

    let mut matches = program()
        .try_get_matches_from(["warm", "run", "--wait", "0.12", "--", "true"])
        .unwrap();
    let Action::Run(args) = Action::from_arg_matches_mut(&mut matches).unwrap() else {
        panic!("expected a run command");
    };
    let Mode::Managed(options) = Build::try_from(args).unwrap().mode else {
        panic!("expected a managed build");
    };
    assert_eq!(options.wait, Duration::from_millis(120));
}
