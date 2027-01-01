use super::{
    history::{Cache, Pending, Report, Reuse, Sync},
    ms,
};
use crate::{
    Options,
    config::{Config, Inspection, InspectionResult, Plan, Tools},
    mirror::{self, MirrorPolicy},
    pool::{LastSuccessfulBuild, Lease},
    process::{ManagedSignals, Output, Run},
    repo::{Repo, path, source_files::SourceFiles},
};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

/// A managed build with its checkout lease and the source output versions captured before it
/// started.
pub(super) struct Build<'a> {
    pub(super) signals: &'a ManagedSignals,
    pub(super) repo: &'a Repo,
    pub(super) lease: &'a Lease,
    pub(super) options: &'a Options,
    pub(super) log: &'a Pending,
    pub(super) config: &'a Config,
    pub(super) requested_outputs: &'a [PathBuf],
    pub(super) versions: &'a [mirror::CapturedOutput],
}

struct PreparedCheckout<'config> {
    tools: Tools,
    plan: Plan<'config>,
    policy: String,
    previous_ref: Option<String>,
    sync: mirror::CheckoutSync,
    restored_caches: Vec<PathBuf>,
    restore_ms: f64,
}

#[derive(Clone, Copy)]
enum CheckoutReuse<'build> {
    Fresh,
    SameOutputPaths(&'build LastSuccessfulBuild),
    ChangedOutputPaths(&'build [PathBuf]),
}

impl Build<'_> {
    /// Runs the build in its leased checkout and records the outcome in the report.
    ///
    /// # Errors
    ///
    /// Preparation, process supervision or output delivery can fail. A nonzero command exit is
    /// recorded in the report.
    pub(super) fn execute(&self, r: &mut Report, branch: Option<String>) -> Result<()> {
        let repo = self.repo;
        let checkout = &self.lease.path;
        let record_path = LastSuccessfulBuild::path(repo, &self.lease.id);

        let PreparedCheckout {
            mut tools,
            mut plan,
            policy,
            previous_ref,
            sync,
            restored_caches,
            restore_ms,
        } = timed(&mut r.sync_ms, || {
            self.prepare_checkout(&r.command, &record_path)
        })?;

        r.restore_ms = Some(restore_ms);
        r.sync = Some(Sync {
            previous_ref,
            kept: sync.kept.clone(),
            cleared: sync.cleared.clone(),
        });
        r.copied = sync.copied;
        r.unchanged = sync.unchanged;

        let reuse = r.reuse.insert(Reuse {
            profile: plan.profile.clone(),
            retain: plan.retain.clone(),
            reset_on_change: plan.reset_on_change.clone(),
            restored_caches,
            ..Reuse::default()
        });
        let execution = timed(&mut r.build_ms, || {
            self.execute_command(&mut tools, &mut plan, reuse, &sync)
        })?;
        r.exit = execution.code;
        if execution.hits + execution.misses > 0 {
            r.cache = Some(Cache {
                hits: execution.hits,
                misses: execution.misses,
            });
        }

        if r.exit != 0 {
            return Ok(());
        }

        timed(&mut r.delivery_ms, || {
            r.write_back = mirror::deliver(
                repo,
                checkout,
                &sync,
                self.versions,
                &self.options.symbols,
                if self.options.write_back {
                    mirror::SourceEdits::Publish
                } else {
                    mirror::SourceEdits::KeepInCheckout
                },
            )?;
            plan.save_build_caches(repo, self.lease)
        })?;

        let preference = self
            .config
            .checkout_preference_from_sync(repo, &r.command, &sync)?;
        let tools = tools.record(checkout)?;
        let last_build = LastSuccessfulBuild {
            signature: sync.signature,
            policy,
            outputs: self.config.outputs.clone(),
            has_output_manifest: Some(plan.save_outputs(&self.lease.id)?),
            inferred_retain: plan.inferred_retain,
            source: repo.source.clone(),
            commit: repo.head.clone().context("missing build revision")?,
            branch,
            preference,
        };
        last_build.save(&record_path, tools)
    }

    fn prepare_checkout(
        &self,
        command: &[String],
        record_path: &Path,
    ) -> Result<PreparedCheckout<'_>> {
        let repo = self.repo;
        let checkout = &self.lease.path;
        self.check_queued_settings(Config::load(repo)?)?;
        let mut source = SourceFiles::new(&repo.source);
        let mut plan = self.config.plan(checkout, repo, command, &mut source)?;
        let policy = self.config.reuse_policy()?;
        let mut previous = if self.lease.created {
            None
        } else {
            LastSuccessfulBuild::open(repo, record_path)?
        };
        crate::filesystem::remove(record_path)?;

        let mut tools = Tools::default();
        let reuse = match &mut previous {
            Some((last, saved)) if last.policy == policy => {
                if last.outputs == self.config.outputs {
                    let complete = match last.has_output_manifest {
                        Some(true) => plan.load_outputs(&self.lease.id)?,
                        Some(false) => true,
                        None => saved.is_empty(),
                    };
                    if complete {
                        tools = std::mem::take(saved);
                        CheckoutReuse::SameOutputPaths(last)
                    } else {
                        CheckoutReuse::Fresh
                    }
                } else {
                    CheckoutReuse::ChangedOutputPaths(&last.outputs)
                }
            }
            _ => CheckoutReuse::Fresh,
        };
        let (sync, mut restored_caches, mut restore_ms) =
            self.synchronise(&mut tools, &mut plan, &reuse, source)?;
        if previous.is_none() {
            let start = Instant::now();
            restored_caches.extend(plan.restore_explicit(repo, checkout)?);
            restore_ms += ms(start.elapsed());
        }

        let previous_ref = previous.map(|(last_build, _)| {
            last_build
                .branch
                .unwrap_or_else(|| last_build.commit.abbreviated().to_owned())
        });
        Ok(PreparedCheckout {
            tools,
            plan,
            policy,
            previous_ref,
            sync,
            restored_caches,
            restore_ms,
        })
    }

    fn synchronise(
        &self,
        tools: &mut Tools,
        plan: &mut Plan<'_>,
        reuse: &CheckoutReuse<'_>,
        source: SourceFiles<'_>,
    ) -> Result<(mirror::CheckoutSync, Vec<PathBuf>, f64)> {
        let repo = self.repo;
        let checkout = &self.lease.path;
        let mut keep_on_reset = Vec::new();
        let previous_signature = match reuse {
            CheckoutReuse::Fresh => {
                crate::filesystem::remove(&crate::config::preparation_state_path(
                    repo,
                    &self.lease.id,
                ))?;
                None
            }
            CheckoutReuse::SameOutputPaths(last_build) => {
                plan.resume(&last_build.inferred_retain)?;
                tools.resume(plan)?;
                Some(last_build.signature.as_str())
            }
            CheckoutReuse::ChangedOutputPaths(previous_outputs) => {
                for prepared in self.config.prepared_outputs() {
                    let mut build_outputs = previous_outputs.iter().chain(&self.config.outputs);
                    if !build_outputs.any(|output| path::overlaps(prepared, output)) {
                        keep_on_reset.push(prepared.clone());
                    }
                }
                None
            }
        };

        let start = Instant::now();
        let restored_caches = if self.lease.created {
            plan.restore_inferred(repo, checkout)?
        } else {
            Vec::new()
        };
        let restore_ms = ms(start.elapsed());
        keep_on_reset.extend_from_slice(&restored_caches);

        let managed = [plan.retain.as_slice(), plan.reset_on_change.as_slice()].concat();
        let source = if self.lease.created {
            SourceFiles::new(&repo.source)
        } else {
            source
        };
        let sync = mirror::sync(
            repo,
            self.lease,
            source,
            &MirrorPolicy {
                retain: &managed,
                include_ignored: &self.config.include_ignored,
                previous_signature,
                discard_ignored: plan.discard_ignored,
                keep_on_reset: &keep_on_reset,
                reset_on_change: &plan.reset_on_change,
            },
        )?;
        self.check_queued_settings(Config::load_mirrored(repo, checkout)?)?;
        Ok((sync, restored_caches, restore_ms))
    }

    fn check_queued_settings(&self, mut current: Config) -> Result<()> {
        current.add_requested_outputs(self.requested_outputs)?;
        ensure!(
            current == *self.config,
            "Build settings changed after this build was queued. Run the build again to use the current settings."
        );
        Ok(())
    }

    fn execute_command(
        &self,
        tools: &mut Tools,
        plan: &mut Plan<'_>,
        reuse: &mut Reuse,
        sync: &mirror::CheckoutSync,
    ) -> Result<crate::process::Execution> {
        let repo = self.repo;
        let checkout = &self.lease.path;
        let env = plan.checkout_environment(repo, checkout)?;
        let prep = Run {
            signals: self.signals,
            lease: self.lease,
            source: &repo.source,
            cwd: checkout,
            env: &env,
            log: self.log.log.as_ref(),
            remarks: None,
        };
        plan.prepare_with(repo, self.lease, &env, &mut reuse.preparation, |cmd| {
            Ok(prep.execute(cmd, Output::Preparation)?.code)
        })?;
        let inspection = tools.inspect(
            plan,
            Inspection {
                checkout,
                env: &env,
                sync,
                prepared: reuse.preparation.iter().any(|step| step.reason.is_some()),
            },
        )?;
        match inspection {
            InspectionResult::Reused => reuse.compiler_settings_reused = true,
            InspectionResult::Failed(message) => reuse.compiler_inspection_error = Some(message),
            InspectionResult::Skipped | InspectionResult::Inspected => {}
        }
        let restored = if self.lease.created {
            plan.restore_tool_cache()?
        } else {
            Vec::new()
        };
        reuse.restored_caches.extend(restored);
        reuse.retain.clone_from(&plan.retain);
        reuse.reset_on_change.clone_from(&plan.reset_on_change);

        let subdir = repo.cwd.strip_prefix(&repo.source)?;
        let cwd = if subdir.is_empty() {
            checkout.clone()
        } else {
            path::resolve(checkout, subdir)?
        };
        fs::create_dir_all(&cwd)?;
        ensure!(
            cwd.canonicalize()?.starts_with(checkout),
            "build directory is outside the checkout"
        );

        Run {
            cwd: &cwd,
            remarks: plan.remarks.as_ref(),
            ..prep
        }
        .execute(&plan.command, Output::Build)
    }
}

fn timed<T>(elapsed: &mut f64, run: impl FnOnce() -> Result<T>) -> Result<T> {
    let start = Instant::now();
    let result = run();
    *elapsed = ms(start.elapsed());
    result
}
