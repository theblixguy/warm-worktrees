//! TypeScript output tracking and incremental build reuse.
mod compiler;
#[cfg(feature = "instrumentation")]
pub mod counts;
mod inspect;
mod outputs;
mod project;
mod settings;
use anyhow::Result;
use compiler::{Identity, Installation};
use outputs::Outputs;
use project::Project;
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use warm_core::config::{Inspection, InspectionResult, OutputFiles, Plan, ToolState, paths};

/// Selects TypeScript by name and recognises a project-local npm launcher.
pub const COMPILER: warm_core::config::Compiler = warm_core::config::Compiler {
    name: "typescript",
    launcher: Some("node_modules/.bin/tsc"),
    load: TypeScript::load,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CompilerInvocation {
    invocation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    config_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    compiler_key: Option<String>,
    #[serde(default)]
    origin: Origin,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    suspended: Option<OutputFiles>,
    state: Outputs,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Origin {
    #[default]
    Verified,
    Declared,
    CleanupOnly,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    #[serde(flatten)]
    current: CompilerInvocation,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    inactive: Vec<CompilerInvocation>,
}

#[derive(Default)]
struct TypeScript {
    previous: Option<CompilerInvocation>,
    inactive: Vec<CompilerInvocation>,
}

impl ToolState for TypeScript {
    fn resume(&mut self, plan: &mut Plan<'_>) -> Result<()> {
        let Some(mut saved) = self.previous.take() else {
            return Ok(());
        };
        if saved.suspended.is_some() && plan.compiler() != Some(COMPILER.name) {
            self.previous = Some(saved);
            return Ok(());
        }
        if !saved.state.eligible(plan)? {
            return Ok(());
        }
        if plan.compiler() != Some(COMPILER.name) {
            saved.suspend(plan)?;
        } else if saved.invocation == invocation(plan)? && saved.origin != Origin::CleanupOnly {
            saved.state.apply(plan)?;
        }
        if saved.missing_build_info() {
            // A redirected build info file can suppress emission after we clear the outputs.
            plan.discard_ignored();
        }
        self.previous = Some(saved);
        Ok(())
    }

    fn inspect(&mut self, plan: &mut Plan<'_>, input: Inspection<'_>) -> Result<InspectionResult> {
        let Inspection {
            checkout,
            env,
            sync,
            prepared,
            ..
        } = input;
        let cwd = checkout.join(plan.subdir()?);
        let Some((project, compiler)) = Self::typescript_command(plan, &cwd, checkout, env) else {
            if let Some(saved) = &mut self.previous {
                saved.suspend(plan)?;
            }
            return Ok(InspectionResult::Skipped);
        };

        if !prepared
            && sync.same_inputs()
            && let Some(identity) = &compiler.identity
        {
            let invocation = invocation(plan)?;
            let path = project.path.strip_prefix(checkout)?;
            if let Some(saved) = self.previous.take_if(|saved| {
                saved.project.as_deref().is_none_or(|p| p == path)
                    && saved.can_reuse(&invocation, identity, checkout)
            }) {
                if !saved.products_intact(checkout) {
                    saved.state.clear_build_info(plan)?;
                }
                self.use_compiler_settings(plan, saved)?;
                return Ok(InspectionResult::Reused);
            }
        }

        let inspect::Inspection { settings, identity } =
            compiler.inspect(&cwd, &plan.command()[1..], env);
        let (settings, outcome) = match settings {
            Ok(settings) => (Some(settings), InspectionResult::Inspected),
            Err(error) => (None, InspectionResult::Failed(format!("{error:#}"))),
        };
        self.prepare_outputs(plan, &input, &project, settings, identity)?;
        Ok(outcome)
    }

    fn record(self: Box<Self>, checkout: &Path) -> Result<Option<Box<RawValue>>> {
        let Self {
            previous,
            mut inactive,
        } = *self;
        inactive.retain(|saved| saved.state.has_outputs(checkout));
        let Some(current) = previous
            .and_then(|inv| inv.recorded(checkout))
            .or_else(|| inactive.pop())
        else {
            return Ok(None);
        };
        Ok(Some(to_raw_value(&Saved { current, inactive })?))
    }
}

impl TypeScript {
    fn load(state: Option<&RawValue>) -> Result<Box<dyn ToolState>> {
        let Some(raw) = state else {
            return Ok(Box::<Self>::default());
        };
        let Saved { current, inactive } = serde_json::from_str(raw.get())?;
        current.validate()?;
        for saved in &inactive {
            saved.validate()?;
            anyhow::ensure!(
                saved.suspended.is_some(),
                "Inactive project has reusable compiler state"
            );
        }
        Ok(Box::new(Self {
            previous: Some(current),
            inactive,
        }))
    }

    fn select_previous(
        &mut self,
        plan: &mut Plan<'_>,
        matches: impl Fn(&CompilerInvocation) -> bool,
    ) -> Result<Option<CompilerInvocation>> {
        if let Some(mut last) = self.previous.take() {
            if matches(&last) {
                return Ok(Some(last));
            }
            if last.project.is_some() && !last.state.output_directories.is_empty() {
                last.suspend(plan)?;
                self.inactive.push(last);
            }
        }
        let Some(index) = self.inactive.iter().position(matches) else {
            return Ok(None);
        };
        let saved = self.inactive.swap_remove(index);
        Ok(saved.state.eligible(plan)?.then_some(saved))
    }

    fn prepare_outputs(
        &mut self,
        plan: &mut Plan<'_>,
        input: &Inspection<'_>,
        project: &Project,
        settings: Option<serde_json::Value>,
        identity: Option<Identity>,
    ) -> Result<()> {
        let checkout = input.checkout;
        let cwd = checkout.join(plan.subdir()?);
        let invocation = invocation(plan)?;
        let path = project.path.strip_prefix(checkout)?.to_owned();
        let inspected = settings.is_some();
        let layout = project.outputs(checkout, settings, identity.as_ref());
        let same_target = |old: &CompilerInvocation| {
            old.invocation == invocation || old.same_destinations(project, &cwd, checkout)
        };
        let previous = self.select_previous(plan, |old| {
            if old.project.is_none() {
                return old.invocation == invocation;
            }
            old.project.as_ref() == Some(&path)
                && (same_target(old)
                    || layout
                        .as_ref()
                        .is_some_and(|(state, _)| old.state.shares_directory(state)))
        })?;
        let same_target = !inspected && previous.as_ref().is_some_and(same_target);
        let Some((state, configs)) = layout else {
            return self.clear_previous_outputs(plan, previous);
        };
        if !state.eligible(plan)? {
            return self.clear_previous_outputs(plan, previous.filter(|_| same_target));
        }

        let known = previous.as_ref().and_then(CompilerInvocation::verified_key);
        let verified = || {
            identity
                .as_ref()
                .filter(|id| known == Some(id.key.as_str()) || id.matches_release())
        };
        let origin = if inspected {
            Origin::Verified
        } else if verified().is_some() {
            Origin::Declared
        } else {
            if same_target
                && previous
                    .as_ref()
                    .is_some_and(|old| !old.state.output_directories.is_empty())
            {
                return self.clear_previous_outputs(plan, previous);
            }
            Origin::CleanupOnly
        };

        let compiler_key = if inspected
            && !input.prepared
            && configs
                .as_ref()
                .is_some_and(|files| files.has_fixed_inputs(checkout, input.sync))
        {
            verified().map(|id| id.key.clone())
        } else {
            None
        };
        let config_key = configs
            .zip(identity)
            .and_then(|(files, identity)| files.key(checkout, &state, &identity.key));
        let current = CompilerInvocation {
            invocation,
            project: Some(path),
            config_key,
            compiler_key,
            output_key: None,
            suspended: None,
            state,
            origin,
        };
        self.prepare_compiler_outputs(plan, input, current, previous.as_ref())
    }

    fn prepare_compiler_outputs(
        &mut self,
        plan: &mut Plan<'_>,
        input: &Inspection<'_>,
        current: CompilerInvocation,
        previous: Option<&CompilerInvocation>,
    ) -> Result<()> {
        current.prepare(plan, input, previous)?;
        if current.origin == Origin::CleanupOnly {
            // A wrapper can redirect the build. Only claim paths the command populates.
            if current.state.vacant(input.checkout) {
                self.previous = Some(current);
            }
            return Ok(());
        }
        current.state.apply(plan)?;
        self.use_compiler_settings(plan, current)
    }

    fn typescript_command(
        plan: &Plan<'_>,
        cwd: &Path,
        checkout: &Path,
        env: &BTreeMap<String, String>,
    ) -> Option<(Project, Installation)> {
        let project = Project::resolve(cwd, checkout, &plan.command()[1..])?;
        let compiler = Installation::resolve(&plan.command()[0], cwd, env)?;
        Some((project, compiler))
    }

    fn clear_previous_outputs(
        &mut self,
        plan: &Plan<'_>,
        previous: Option<CompilerInvocation>,
    ) -> Result<()> {
        if let Some(mut saved) = previous {
            saved.clear(plan)?;
            saved.suspended = None;
            saved.origin = Origin::CleanupOnly;
            self.previous = Some(saved);
        }
        Ok(())
    }

    fn use_compiler_settings(
        &mut self,
        plan: &mut Plan<'_>,
        current: CompilerInvocation,
    ) -> Result<()> {
        if current.state.no_emit && current.origin == Origin::Verified {
            plan.snapshot(
                "typescript:noEmit",
                &current.state.options_key,
                current.state.build_info.iter().cloned().collect(),
            )?;
        }
        self.previous = Some(current);
        Ok(())
    }
}
impl CompilerInvocation {
    fn suspend(&mut self, plan: &Plan<'_>) -> Result<()> {
        if self.suspended.is_none() {
            self.suspended = Some(plan.output_files(&self.state.output_directories)?);
            self.origin = Origin::CleanupOnly;
        }
        Ok(())
    }

    fn clear(&self, plan: &Plan<'_>) -> Result<()> {
        if let Some(files) = &self.suspended {
            self.state.clear_shared(plan, &self.state, Some(files))
        } else {
            self.state.clear(plan)
        }
    }

    fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.config_key
                .iter()
                .chain(&self.compiler_key)
                .chain(&self.output_key)
                .chain(std::iter::once(&self.state.options_key))
                .all(|key| warm_core::mirror::is_sha256_digest(key)),
            "Invalid TypeScript options digest"
        );
        anyhow::ensure!(
            !self.missing_build_info() || self.origin == Origin::CleanupOnly,
            "Missing TypeScript build info path"
        );
        anyhow::ensure!(
            self.suspended.is_none() || self.origin == Origin::CleanupOnly,
            "Invalid suspended outputs"
        );
        if let Some(project) = &self.project {
            paths::normalize(project)?;
        }
        for path in self.state.paths() {
            paths::normalize(path)?;
        }
        Ok(())
    }

    fn same_destinations(&self, project: &Project, cwd: &Path, checkout: &Path) -> bool {
        let Ok((directory, command)) =
            serde_json::from_str::<(PathBuf, Vec<String>)>(&self.invocation)
        else {
            return false;
        };
        if checkout.join(directory) != cwd {
            return false;
        }
        command
            .get(1..)
            .and_then(|args| Project::resolve(cwd, checkout, args))
            .is_some_and(|old| old.same_destinations(project))
    }

    fn recorded(mut self, checkout: &Path) -> Option<Self> {
        if self.suspended.is_some() {
            return self.state.has_outputs(checkout).then_some(self);
        }
        if self.origin == Origin::CleanupOnly {
            self.state.retain_observed(checkout);
            self.state.paths().next()?;
        } else if !self.state.no_emit {
            self.output_key = self.state.fingerprint(checkout);
        }
        Some(self)
    }

    fn missing_build_info(&self) -> bool {
        self.state.build_info.is_none()
    }

    fn can_reuse(&self, invocation: &str, identity: &Identity, checkout: &Path) -> bool {
        self.invocation == invocation
            && self.verified_key() == Some(identity.key.as_str())
            && self.state.exists(checkout)
    }

    fn products_intact(&self, checkout: &Path) -> bool {
        self.state.no_emit
            || self.output_key.is_some() && self.output_key == self.state.fingerprint(checkout)
    }

    fn verified_key(&self) -> Option<&str> {
        match self.origin {
            Origin::Verified => self.compiler_key.as_deref(),
            Origin::Declared | Origin::CleanupOnly => None,
        }
    }

    fn prepare(
        &self,
        plan: &Plan<'_>,
        input: &Inspection<'_>,
        previous: Option<&Self>,
    ) -> Result<()> {
        let checkout = input.checkout;
        let compatible = previous.is_some_and(|old| old.compatible_with(self));
        if !compatible && let Some(old) = previous {
            if old.invocation == self.invocation {
                old.clear(plan)?;
            } else {
                old.state
                    .clear_shared(plan, &self.state, old.suspended.as_ref())?;
            }
        }
        if self.origin == Origin::CleanupOnly {
            return Ok(());
        }
        if !self.state.no_emit && input.prepared {
            self.state.clear(plan)?;
        } else if !compatible || !previous.is_some_and(|old| old.products_intact(checkout)) {
            self.state.clear_build_info(plan)?;
        }
        Ok(())
    }

    fn compatible_with(&self, current: &Self) -> bool {
        self.origin != Origin::CleanupOnly
            && current.origin != Origin::CleanupOnly
            && self.state.no_emit == current.state.no_emit
            && self.state.build_info == current.state.build_info
            && self.state.output_directories == current.state.output_directories
            && match (self.origin, current.origin) {
                (Origin::Verified, Origin::Verified) => {
                    self.state.options_key == current.state.options_key
                }
                _ => {
                    self.invocation == current.invocation
                        && self.config_key.is_some()
                        && self.config_key == current.config_key
                }
            }
    }
}

fn invocation(plan: &Plan<'_>) -> Result<String> {
    Ok(serde_json::to_string(&(plan.subdir()?, plan.command()))?)
}
