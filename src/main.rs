//! Warm runs builds in reusable Git worktrees and returns requested outputs to the source worktree.

mod build;
mod cli;
mod config;
mod filesystem;
mod mirror;
mod pool;
mod process;
mod repo;

use std::{env, fs, path::Path, process::ExitCode};

use anyhow::Result;
use build::history;
use clap::FromArgMatches;
use clap::error::{ContextKind, ContextValue, ErrorKind};
use cli::{Action, Build, CacheCommand, Mode};
use config::Config;
use repo::Repo;

fn main() -> ExitCode {
    match run() {
        Ok(status) => ExitCode::from(u8::try_from(status).unwrap_or(1)),
        Err(error) => {
            eprintln!("warm: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<i32> {
    let args: Vec<_> = env::args_os().collect();
    if args.len() == 2 && (args[1] == "--version" || args[1] == "-V") {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }

    let mut program = cli::program();
    if args.len() == 1 {
        program.print_help()?;
        return Ok(0);
    }

    let mut matches = match program.try_get_matches_from_mut(&args) {
        Ok(matches) => matches,
        Err(error) => {
            if error.kind() == ErrorKind::InvalidValue
                && matches!(error.get(ContextKind::InvalidValue), Some(ContextValue::String(value)) if value.is_empty())
            {
                let flag = error.get(ContextKind::InvalidArg);
                return Err(anyhow::anyhow!(
                    "argument missing for {}",
                    flag.map_or_else(|| "build option".into(), ToString::to_string)
                ));
            }

            error.print()?;
            if error.use_stderr() {
                if args.get(1).is_some_and(|arg| arg == "run")
                    && error.kind() == ErrorKind::UnknownArgument
                    && matches!(error.get(ContextKind::InvalidArg), Some(ContextValue::String(arg)) if !arg.starts_with('-'))
                {
                    eprintln!("Put -- before the build command.");
                }
                return Ok(1);
            }

            return Ok(0);
        }
    };
    execute(Action::from_arg_matches_mut(&mut matches)?)
}

fn execute(action: Action) -> Result<i32> {
    match action {
        Action::Commands(output) => cli::catalogue(output.format())?,
        Action::Run(args) => {
            let request = Build::try_from(args)?;
            let mut repo = Repo::open(request.from.as_deref().unwrap_or(Path::new(".")))?;
            return match request.mode {
                Mode::InPlace => {
                    let env = Config::load(&repo)?.environment(&repo)?;
                    process::in_place(&repo, &request.command, &env)
                }
                Mode::Managed(options) => build::run(&mut repo, &request.command, &options),
            };
        }
        Action::Review { base, paths } => {
            repo::review::show(&Repo::open(Path::new("."))?, &base, &paths)?;
        }
        Action::Explain(output) => with_locked_repository(|repo| {
            history::show(repo, &history::View::Explain, output.format())
        })?,
        Action::History(output) => with_locked_repository(|repo| {
            history::show(repo, &history::View::History, output.format())
        })?,
        Action::Cache(CacheCommand::Save) => with_locked_repository(|repo| {
            pool::ensure_can_save_caches(repo)?;
            Config::load(repo)?.save_caches(repo)
        })?,
        Action::CachePath => with_locked_repository(|repo| {
            let cache = repo.state.join("cache");
            fs::create_dir_all(&cache)?;
            println!("{}", cache.display());
            Ok(())
        })?,
        Action::Checkout(cmd) => with_locked_repository(|repo| cmd.execute(repo))?,
        Action::Pool(cmd) => with_locked_repository(|repo| cmd.execute(repo))?,
    }
    Ok(0)
}

fn with_locked_repository(run: impl FnOnce(&Repo) -> Result<()>) -> Result<()> {
    let repo = Repo::open(Path::new("."))?;
    let _guard = pool::lock(&repo)?;
    mirror::recover(&repo)?;
    run(&repo)
}
