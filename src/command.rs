use std::time::Duration;

use anyhow::Result;
use clap::{ArgGroup, Args, Subcommand};

use crate::cli::OutputArgs;
use warm_core::pool::LockedPool;
use warm_core::pool::{
    edit, inspect, prune,
    prune::{CheckoutSelection, PrunePolicy, Removal},
};

/// Commands for inspecting the repository and managing editing checkouts.
#[derive(Subcommand)]
pub(crate) enum CheckoutCommand {
    #[command(about = "Check repository configuration and available disk space.")]
    Doctor(OutputArgs),
    #[command(about = "Show active builds, editing checkouts and queued commands.")]
    Status(OutputArgs),
    #[command(about = "Print the checkout path for a branch.")]
    Acquire {
        #[arg(
            short = 'b',
            long = "branch",
            help = "Create the branch at the current revision."
        )]
        create: bool,
        #[arg(value_name = "branch")]
        name: String,
    },
    #[command(about = "Return an editing checkout to the pool.")]
    Release {
        #[arg(value_name = "branch")]
        branch: Option<String>,
    },
    #[command(about = "Remove inactive managed checkouts and saved build caches.")]
    Prune(RemovalArgs),
}

/// Commands for listing and reclaiming build checkouts.
#[derive(Subcommand)]
pub(crate) enum PoolCommand {
    #[command(about = "List this repository's build checkouts.")]
    List {
        #[arg(long, help = "Include the allocated size of each directory.")]
        sizes: bool,
        #[command(flatten)]
        output: OutputArgs,
    },
    #[command(about = "Reclaim space from idle checkouts.",
        override_usage = "warm pool prune (--min-free-gib <size> | --keep <count> [--older-than <days>] | --older-than <days>) [--dry-run]",
        group(ArgGroup::new("retention").args(["min_free_gib", "keep", "older_than"]).required(true).multiple(true)))]
    Prune {
        #[arg(long, value_name = "size", conflicts_with_all = ["keep", "older_than"], help = "Remove idle checkouts until the volume has this much free space.")]
        min_free_gib: Option<f64>,
        #[arg(
            long,
            value_name = "count",
            help = "Keep the most recently used checkouts."
        )]
        keep: Option<u64>,
        #[arg(
            long,
            value_name = "days",
            help = "Remove checkouts unused for this many days."
        )]
        older_than: Option<f64>,
        #[command(flatten)]
        removal: RemovalArgs,
    },
    #[command(about = "Remove idle build checkouts.",
        override_usage = "warm pool remove (<n> [--dry-run] | --all <--yes|--dry-run>)",
        group(ArgGroup::new("selection").args(["n", "all"]).required(true)),
        group(ArgGroup::new("confirmation").args(["yes", "dry_run"]).multiple(true)))]
    Remove {
        #[arg(long, requires = "confirmation", help = "Select every build checkout.")]
        all: bool,
        #[arg(long, help = "Confirm removal of all idle build checkouts.")]
        yes: bool,
        #[command(flatten)]
        removal: RemovalArgs,
        #[arg(value_name = "n")]
        n: Option<String>,
    },
}

/// Selects a preview or removal of the matching checkouts.
#[derive(Args)]
pub(crate) struct RemovalArgs {
    #[arg(long, help = "List what would be removed.")]
    dry_run: bool,
}

impl CheckoutCommand {
    /// Runs the command while the caller holds the repository lock.
    ///
    /// # Errors
    ///
    /// Propagates errors from the requested checkout operation.
    pub(crate) fn execute(self, pool: &mut LockedPool) -> Result<()> {
        match self {
            Self::Status(output) => inspect::status(pool, output.format()),
            Self::Doctor(output) => inspect::doctor(pool, output.format()),
            Self::Acquire { name, create } => {
                let mode = if create {
                    edit::BranchMode::Create
                } else {
                    edit::BranchMode::Checkout
                };
                edit::acquire(pool, &name, mode)
            }
            Self::Release { branch } => edit::release(pool, branch.as_deref()),
            Self::Prune(removal) => prune::prune(pool, removal.mode()),
        }
    }
}

impl PoolCommand {
    /// Runs the command while the caller holds the repository lock.
    ///
    /// # Errors
    ///
    /// Propagates errors from the requested checkout operation.
    pub(crate) fn execute(self, pool: &mut LockedPool) -> Result<()> {
        match self {
            Self::List { sizes, output } => {
                let details = if sizes {
                    inspect::Details::WithSizes
                } else {
                    inspect::Details::Full
                };
                inspect::list(pool, details, output.format())
            }
            Self::Prune {
                min_free_gib,
                keep,
                older_than,
                removal,
            } => {
                let policy = if let Some(gib) = min_free_gib {
                    PrunePolicy::FreeSpace(gib.try_into()?)
                } else {
                    PrunePolicy::Retention {
                        keep: keep.unwrap_or_default(),
                        minimum_age: older_than
                            .map(|days| Duration::try_from_secs_f64(days * 86_400.0))
                            .transpose()?,
                    }
                };
                prune::prune_builds(pool, policy, removal.mode())
            }
            Self::Remove { n, removal, .. } => {
                let selection = n
                    .as_deref()
                    .map_or(CheckoutSelection::All, CheckoutSelection::Number);
                prune::remove_selected(pool, selection, removal.mode())
            }
        }
    }
}

impl RemovalArgs {
    fn mode(self) -> Removal {
        if self.dry_run {
            Removal::Preview
        } else {
            Removal::Apply
        }
    }
}
