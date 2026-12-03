mod pattern;
mod planning;
mod step_inputs;

use super::{
    Plan,
    arguments::{ArgumentFilter, validate_executable, variable},
    paths::{self, checked, metadata, read_json, write_json},
};
use crate::{
    build::history::Preparation,
    pool::{BuildCheckoutId, Lease},
    repo::Repo,
};
use anyhow::{Result, bail, ensure};
use planning::{Action, Planned, schedule};

use step_inputs::StepInputs;

use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, FileTimes},
    path::{Path, PathBuf},
};

/// A configured command that regenerates outputs when its file or environment inputs change.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Step {
    when: Option<When>,
    run: Vec<String>,
    #[serde(default)]
    inputs: Vec<PathBuf>,
    pub(super) outputs: Vec<PathBuf>,
    #[serde(default)]
    env_inputs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct When {
    executable: String,
    subcommands: Option<Vec<String>>,
    flags: Option<Vec<String>>,
    skip_first_prefix: Option<String>,
}

/// A preparation step and the result of matching its condition against this invocation.
#[derive(Debug)]
pub(super) struct StepSelection<'config> {
    definition: &'config Step,
    matches_command: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    steps: Vec<Option<StepInputs>>,
    writers: Vec<(PathBuf, Vec<usize>)>,
}

impl Plan<'_> {
    /// Runs stale preparation steps in declaration order and records the decisions for this build.
    ///
    /// # Errors
    ///
    /// Stops before a consumer if a skipped generator needs to run. Failed preparation leaves no
    /// reusable step record.
    pub(crate) fn prepare_with(
        &self,
        repo: &Repo,
        lease: &Lease,
        env: &BTreeMap<String, String>,
        decisions: &mut Vec<Preparation>,
        mut run: impl FnMut(&[String]) -> Result<i32>,
    ) -> Result<()> {
        if self.steps.is_empty() {
            return Ok(());
        }

        let checkout = lease.path.as_path();
        let path = preparation_state_path(repo, &lease.id);
        let mut state = read_json::<State>(&path)?.unwrap_or_default();
        paths::remove(&path)?;

        let prior = state.writers.into_iter().collect();
        let (schedule, writers) = schedule(self, checkout, prior)?;
        state.steps.resize_with(self.steps.len(), || None);

        let mut rewritten = BTreeSet::new();

        let inputs = self.preparation_inputs(repo, checkout, &schedule)?;

        for (i, item) in schedule.into_iter().enumerate() {
            if matches!(item.action, Action::Skip) {
                continue;
            }

            for p in &item.clear {
                paths::remove(&checked(checkout, p)?)?;
            }

            let step_inputs = item.capture_inputs(checkout, &inputs, env)?;
            let why =
                item.rerun_reason(state.steps[i].as_ref(), &step_inputs, checkout, &rewritten)?;

            if let Action::Verify(ref output) = item.action {
                if let Some(reason) = why {
                    bail!(
                        "Preparation needs {}, but the when condition skips {}. {reason}. \
                         Match the generator and its consumer to the same commands.",
                        output.display(),
                        item.step.run.join(" ")
                    );
                }

                continue;
            }

            let needed = why.is_some();
            decisions.push(Preparation {
                executable: item.step.run[0].clone(),
                reason: why,
            });
            if needed {
                run_step(item.step, checkout, &mut run)?;
                rewritten.extend(item.step.outputs.iter().cloned());
                state.steps[i] = Some(step_inputs);
            }
        }

        state.writers = writers.into_iter().collect();
        write_json(&path, &state)?;

        Ok(())
    }

    fn preparation_inputs(
        &self,
        repo: &Repo,
        checkout: &Path,
        schedule: &[Planned<'_>],
    ) -> Result<BTreeSet<PathBuf>> {
        let mut inputs = BTreeSet::new();

        let bases = schedule
            .iter()
            .filter(|step| !matches!(step.action, Action::Skip))
            .flat_map(|step| &step.patterns)
            .map(|pattern| pattern.base.as_path())
            .collect::<Vec<_>>();
        if bases.is_empty() {
            return Ok(inputs);
        }
        let roots = bases
            .iter()
            .map(|base| base.iter().next())
            .collect::<Option<BTreeSet<_>>>()
            .unwrap_or_default();
        for name in paths::source_paths_under(&repo.source, paths::SourceKind::All, roots)? {
            let mut excluded = self.retain.iter().chain(&self.config.outputs);
            if !bases.iter().any(|base| name.starts_with(base))
                || excluded.any(|path| name.starts_with(path))
            {
                continue;
            }
            for parent in name.ancestors().filter(|p| !p.is_empty()) {
                if !inputs.insert(parent.to_owned()) {
                    break;
                }
            }
        }

        for p in &self.config.include_ignored {
            entries(checkout, p, &mut |p, _| {
                inputs.insert(p.to_owned());
                Ok(())
            })?;
        }

        Ok(inputs)
    }
}

impl Planned<'_> {
    fn rerun_reason(
        &self,
        previous: Option<&StepInputs>,
        current: &StepInputs,
        checkout: &Path,
        rewritten: &BTreeSet<PathBuf>,
    ) -> Result<Option<String>> {
        if let Some(change) = step_inputs::input_change(previous, current) {
            return Ok(Some(change));
        }
        if let Some(path) = &self.restore {
            return Ok(Some(format!("Restore shared output: {}", path.display())));
        }
        if self
            .step
            .outputs
            .iter()
            .any(|path| rewritten.contains(path))
        {
            return Ok(Some("An earlier step wrote the shared output".into()));
        }
        for path in &self.step.outputs {
            if metadata(&checked(checkout, path)?)?.is_none() {
                return Ok(Some(format!("Missing output: {}", path.display())));
            }
        }
        Ok(None)
    }
}

impl Step {
    /// Matches this step's executable and argument conditions against the build command.
    pub(super) fn select(&self, names: &[String], command: &[String]) -> StepSelection<'_> {
        let matches_command = self
            .when
            .as_ref()
            .is_none_or(|when| names.contains(&when.executable) && when.filter().matches(command));
        StepSelection {
            definition: self,
            matches_command,
        }
    }

    /// Validates the command, input patterns and output paths before scheduling this step.
    ///
    /// # Errors
    ///
    /// Returns an error for missing inputs or outputs, invalid paths or an invalid command
    /// condition.
    pub(super) fn validate(&mut self) -> Result<()> {
        ensure!(
            self.run.first().is_some_and(|s| !s.is_empty()),
            "Expected a preparation command"
        );
        ensure!(!self.outputs.is_empty(), "Expected preparation outputs");
        ensure!(
            !self.inputs.is_empty() || !self.env_inputs.is_empty(),
            "A preparation step needs at least one file input or environment variable"
        );
        ensure!(
            self.env_inputs.iter().all(|s| variable(s)),
            "Invalid environment variable name"
        );

        if let Some(w) = &self.when {
            validate_executable(&w.executable)?;
            w.filter().validate()?;
        }

        for path in self.inputs.iter_mut().chain(&mut self.outputs) {
            *path = paths::normalize(path)?;
        }

        Ok(())
    }
}

impl When {
    fn filter(&self) -> ArgumentFilter<'_> {
        ArgumentFilter {
            subcommands: self.subcommands.as_deref(),
            flags: self.flags.as_deref(),
            skip_first_prefix: self.skip_first_prefix.as_deref(),
        }
    }
}

/// Locates the record of preparation steps completed in a checkout.
pub(crate) fn preparation_state_path(repo: &Repo, checkout: &BuildCheckoutId) -> PathBuf {
    repo.state.join(checkout).with_extension("prepare.json")
}

fn entries(
    root: &Path,
    name: &Path,
    visit: &mut impl FnMut(&Path, &fs::Metadata) -> Result<()>,
) -> Result<()> {
    let root_path = checked(root, name)?;
    if let Some(m) = metadata(&root_path)? {
        visit(name, &m)?;
        if m.is_dir() {
            for child in fs::read_dir(&root_path)? {
                let child = child?;
                if !child.file_name().eq_ignore_ascii_case(".git") {
                    entries(root, &name.join(child.file_name()), visit)?;
                }
            }
        }
    }

    Ok(())
}

fn run_step(
    step: &Step,
    checkout: &Path,
    run: &mut impl FnMut(&[String]) -> Result<i32>,
) -> Result<()> {
    let mut before = Vec::new();
    for name in &step.outputs {
        entries(checkout, name, &mut |p, m| {
            if m.is_file() {
                before.push((
                    p.to_owned(),
                    paths::file_version(&checked(checkout, p)?)?,
                    m.accessed()?,
                    m.modified()?,
                ));
            }

            Ok(())
        })?;
    }

    let exit = run(&step.run)?;
    ensure!(
        exit == 0,
        "Preparation failed (exit {exit}): {}",
        step.run.join(" ")
    );

    for p in &step.outputs {
        ensure!(
            metadata(&checked(checkout, p)?)?.is_some(),
            "Preparation did not produce {}",
            p.display()
        );
    }

    for (name, version, atime, mtime) in before {
        let path = checked(checkout, &name)?;
        if let Some(m) = metadata(&path)?
            && m.is_file()
            && (m.modified()? != mtime || m.accessed()? != atime)
            && paths::file_version(&path)? == version
        {
            fs::set_times_nofollow(
                &path,
                FileTimes::new().set_accessed(atime).set_modified(mtime),
            )?;
        }
    }

    Ok(())
}
