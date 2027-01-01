mod execution;
pub mod history;

use crate::{
    Options,
    config::{Config, discard_failed_snapshots},
    mirror, pool,
    process::ManagedSignals,
    repo::Repo,
};
use anyhow::{Result, ensure};
use execution::Build;
use history::{Pending, Report};
use std::time::{Duration, Instant};

/// Runs the command in a leased checkout and returns its exit code.
///
/// # Errors
///
/// Warm can fail to reserve or prepare the checkout, deliver outputs or record the build.
pub fn run(repo: &mut Repo, cmd: &[String], options: &Options) -> Result<i32> {
    crate::process::validate_command(cmd)?;
    let start = Instant::now();
    let signals = ManagedSignals::install()?;
    let mut config = Config::load(repo)?;
    let requested_outputs = mirror::requested_outputs(&options.outputs, &options.symbols)?;
    config.add_requested_outputs(&requested_outputs)?;

    let (lease, versions) =
        pool::reserve(repo, options.pool_size, options.wait, cmd, &config, || {
            mirror::capture_outputs(repo, &config.outputs)
        })?;

    let pending = Pending::start(repo, &lease.id, options.logging)?;
    let branch = repo.refresh_revision()?;
    let mut report = Report {
        source: repo.source.clone(),
        checkout: lease.path.clone(),
        command: cmd.to_owned(),
        source_ref: branch
            .clone()
            .or_else(|| repo.head.as_ref().map(|id| id.abbreviated().to_owned())),
        created_checkout: Some(lease.created),
        queued_ms: ms(start.elapsed()),
        exit: 1,
        ..Report::default()
    };

    let build = Build {
        signals: &signals,
        repo,
        lease: &lease,
        options,
        log: &pending,
        config: &config,
        requested_outputs: &requested_outputs,
        versions: &versions,
    };
    let result = build.execute(&mut report, branch);
    if let Err(error) = &result {
        report.exit = 1;
        report.failure = Some(format!("{error:#}"));
    }

    if report.exit != 0
        && let Err(error) = discard_failed_snapshots(repo, &lease.id)
    {
        eprintln!("warm: {error:#}");
    }

    let child_succeeded = report.exit == 0;
    let mut errors = Vec::new();
    if let Err(error) = lease.mark_used() {
        if child_succeeded {
            report.exit = 1;
            report.failure = Some(format!("{error:#}"));
            errors.push(format!("{error:#}"));
        } else {
            eprintln!("warm: {error:#}");
        }
    }

    if let Err(error) = pending.publish(repo, &report) {
        if child_succeeded {
            errors.push(format!("{error:#}"));
        } else {
            eprintln!("warm: {error:#}");
        }
    }

    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    result?;
    Ok(report.exit)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}
