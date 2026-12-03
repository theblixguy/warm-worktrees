mod build;
mod catalogue;

pub(crate) use build::{Build, Logging, Mode, Options};
pub(crate) use catalogue::catalogue;
use clap::{Args, Command, Subcommand};

use crate::pool::{CheckoutCommand, PoolCommand};

/// A Warm command and the arguments Clap validated for it.
#[derive(Subcommand)]
#[command(about = "Reuse build checkouts across Git worktrees.")]
pub(crate) enum Action {
    #[command(about = "Run a command in a build checkout or your own worktree.")]
    Run(build::RunArgs),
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

/// Operations on saved build caches.
#[derive(Subcommand)]
pub(crate) enum CacheCommand {
    #[command(about = "Save the caches listed in copyToNewCheckouts for use in other checkouts.")]
    Save,
}

/// The output format for commands that support both terminal text and JSON.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Text,
    Json,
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

/// Builds the command definitions shared by the argument parser and command catalogue.
pub(crate) fn program() -> Command {
    Action::augment_subcommands(
        Command::new("warm")
            .version(env!("CARGO_PKG_VERSION"))
            .disable_help_subcommand(true),
    )
}
