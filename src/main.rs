//! Warm runs builds in reusable Git worktrees and returns requested outputs to the source worktree.

mod cli;
mod command;
#[cfg(test)]
mod counts;
use std::{
    env, fs,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, ExitCode},
};
use warm_core::{build, config, pool::LockedPool, process, repo};

use anyhow::{Context, Result};
use build::history;
use clap::FromArgMatches;
use clap::error::{ContextKind, ContextValue, ErrorKind};
use cli::{Action, Build, CacheCommand, Mode};
use config::Config;
use repo::Repo;

static PROFILES: config::Profiles = config::Profiles::new(
    include_str!("../profiles.json5"),
    &[warm_typescript::COMPILER],
);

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

    if let Some(git_args) = cli::git_args(&args[1..]) {
        return Err(Command::new("git").args(git_args).exec()).context("Starting Git");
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
    let pool = || LockedPool::open(Repo::open(&PROFILES, Path::new("."))?);
    match action {
        Action::Commands(output) => cli::catalogue(output.format())?,
        Action::Worktree(cli::WorktreeCommand::Add {
            branch,
            path,
            revision,
        }) => {
            Repo::open(&PROFILES, Path::new("."))?.add_worktree(
                &path,
                branch.as_deref(),
                revision.as_deref(),
            )?;
        }
        Action::Run(args) => {
            let request = Build::try_from(args)?;
            let mut repo =
                Repo::open(&PROFILES, request.from.as_deref().unwrap_or(Path::new(".")))?;
            return match request.mode {
                Mode::InPlace => {
                    let env = Config::load(&repo)?.environment(&repo)?;
                    process::in_place(&repo, &request.command, &env)
                }
                Mode::Managed(options) => build::run(&mut repo, &request.command, &options),
            };
        }
        Action::Review { base, paths } => {
            repo::review::show(&Repo::open(&PROFILES, Path::new("."))?, &base, &paths)?;
        }
        Action::Explain(output) => {
            history::show(&pool()?, &history::View::Explain, output.format())?;
        }
        Action::History(output) => {
            history::show(&pool()?, &history::View::History, output.format())?;
        }
        Action::Cache(CacheCommand::Save) => pool()?.save_caches()?,
        Action::CachePath => {
            let pool = pool()?;
            let cache = pool.cache_directory();
            fs::create_dir_all(&cache)?;
            println!("{}", cache.display());
        }
        Action::Checkout(cmd) => cmd.execute(&mut pool()?)?,
        Action::Pool(cmd) => cmd.execute(&mut pool()?)?,
    }
    Ok(0)
}
