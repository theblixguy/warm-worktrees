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
use project::{ConfigFiles, Project};
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use warm_core::config::{Inspection, InspectionResult, Plan, ToolState, paths};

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
    state: Outputs,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Origin {
    #[default]
    #[serde(rename = "verified")]
    Inspected,
    Declared,
    CleanupOnly,
}

#[derive(Default)]
struct TypeScript {
    saved: Option<CompilerInvocation>,
    observe_outputs: bool,
}

impl ToolState for TypeScript {
    fn resume(&mut self, plan: &mut Plan<'_>) -> Result<()> {
        let Some(saved) = &mut self.saved else {
            return Ok(());
        };
        if plan.compiler() != Some(COMPILER.name) {
            saved.origin = Origin::CleanupOnly;
            return Ok(());
        }
        if !saved.state.eligible(plan)? {
            self.saved = None;
            return Ok(());
        }
        if saved.missing_build_info() {
            // Keep the known directories for selective cleanup. A redirected build info
            // file elsewhere can suppress emission after we remove the old products.
            saved.state.apply(plan)?;
            plan.discard_ignored();
        } else if saved.invocation == invocation(plan)? && saved.origin != Origin::CleanupOnly {
            saved.state.apply(plan)?;
        }
        Ok(())
    }

    fn inspect(&mut self, plan: &mut Plan<'_>, input: Inspection<'_>) -> Result<InspectionResult> {
        let checkout = input.checkout;
        let cwd = checkout.join(plan.subdir()?);
        let Some((project, compiler)) = Self::typescript_command(plan, &cwd, checkout, input.env)
        else {
            if let Some(saved) = &mut self.saved {
                saved.origin = Origin::CleanupOnly;
            }
            return Ok(InspectionResult::Skipped);
        };

        let path = project.path.strip_prefix(checkout)?;
        let invocation = invocation(plan)?;
        self.saved
            .take_if(|old| old.project.as_deref().is_some_and(|p| p != path));
        if let Some(saved) = &self.saved
            && saved.can_reuse(&invocation, &compiler, &input)
        {
            saved.prepare(plan, &input, Some(saved))?;
            return Ok(InspectionResult::Reused);
        }

        let inspection = compiler.inspect(&cwd, &plan.command()[1..], input.env);
        let outcome = match &inspection.settings {
            Ok(_) => InspectionResult::Inspected,
            Err(error) => InspectionResult::Failed(format!("{error:#}")),
        };
        self.observe_outputs = inspection.settings.is_err();
        self.prepare_outputs(plan, &input, &cwd, project, invocation, inspection)?;
        Ok(outcome)
    }

    fn record(self: Box<Self>, checkout: &Path) -> Result<Option<Box<RawValue>>> {
        let Some(mut current) = self.saved else {
            return Ok(None);
        };
        if self.observe_outputs && current.origin == Origin::CleanupOnly {
            current.state.retain_observed(checkout);
            if current.state.paths().next().is_none() {
                return Ok(None);
            }
        } else if current.origin != Origin::CleanupOnly {
            current.output_key = current.state.build_info_key(checkout);
        }
        Ok(Some(to_raw_value(&current)?))
    }
}

impl TypeScript {
    fn load(state: Option<&RawValue>) -> Result<Box<dyn ToolState>> {
        let saved = state
            .map(|raw| serde_json::from_str::<CompilerInvocation>(raw.get()))
            .transpose()?;
        if let Some(saved) = &saved {
            saved.validate()?;
        }
        Ok(Box::new(Self {
            saved,
            ..Self::default()
        }))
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

    fn prepare_outputs(
        &mut self,
        plan: &mut Plan<'_>,
        input: &Inspection<'_>,
        cwd: &Path,
        project: Project,
        invocation: String,
        inspection: inspect::Inspection,
    ) -> Result<()> {
        let checkout = input.checkout;
        let path = project.path.strip_prefix(checkout)?.to_owned();
        let previous = self.saved.take();
        let same_target = previous.as_ref().is_some_and(|old| {
            old.invocation == invocation || old.same_destinations(&project, cwd, checkout)
        });
        let inspect::Inspection { settings, identity } = inspection;
        let inspected = settings.is_ok();
        let Some((state, configs)) = project.outputs(checkout, settings.ok(), identity.as_ref())
        else {
            return self.clear_previous_outputs(plan, previous.filter(|_| same_target));
        };
        if !state.eligible(plan)? {
            return self
                .clear_previous_outputs(plan, previous.filter(|_| same_target && !inspected));
        }

        let known = previous.as_ref().and_then(CompilerInvocation::verified_key);
        let (origin, compiler_key) = if inspected {
            let key = identity
                .as_ref()
                .and_then(|id| id.reuse_key(input, configs.as_ref(), known));
            (Origin::Inspected, key)
        } else if identity.as_ref().is_some_and(|id| id.verified(known)) {
            (Origin::Declared, None)
        } else if same_target
            && previous
                .as_ref()
                .is_some_and(|old| !old.state.output_directories.is_empty())
        {
            return self.clear_previous_outputs(plan, previous);
        } else {
            (Origin::CleanupOnly, None)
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
            state,
            origin,
        };
        current.prepare(plan, input, previous.as_ref())?;
        self.saved = Some(current);
        Ok(())
    }

    fn clear_previous_outputs(
        &mut self,
        plan: &mut Plan<'_>,
        previous: Option<CompilerInvocation>,
    ) -> Result<()> {
        if let Some(mut saved) = previous {
            saved.state.clear(plan)?;
            plan.track_outputs(&saved.state.output_directories)?;
            saved.origin = Origin::CleanupOnly;
            self.saved = Some(saved);
        }
        Ok(())
    }
}

impl Identity {
    fn reuse_key(
        &self,
        input: &Inspection<'_>,
        configs: Option<&ConfigFiles>,
        known: Option<&str>,
    ) -> Option<String> {
        if input.prepared || !configs?.has_fixed_inputs(input.checkout, input.sync) {
            return None;
        }
        self.verified(known).then(|| self.key.clone())
    }

    fn verified(&self, known: Option<&str>) -> bool {
        known == Some(self.key.as_str()) || self.matches_release()
    }
}

impl CompilerInvocation {
    fn prepare(
        &self,
        plan: &mut Plan<'_>,
        input: &Inspection<'_>,
        previous: Option<&Self>,
    ) -> Result<()> {
        let state = &self.state;
        if let Some(old) = previous
            && old.invocation == self.invocation
            && old.state.output_directories != state.output_directories
        {
            old.state.clear(plan)?;
        }
        let compatible = previous.filter(|old| old.compatible_with(self));
        if compatible.is_none() || input.prepared && !state.no_emit {
            let recorded = state.clear_products(plan)?;
            if self.origin != Origin::CleanupOnly
                || recorded
                || previous.is_some_and(|old| old.state.build_info == state.build_info)
            {
                state.clear_build_info(plan)?;
            }
        }
        if !state.no_emit {
            let intact = plan.track_outputs(&state.output_directories)?;
            if let Some(old) = compatible
                && (!intact
                    || old.output_key.is_none()
                    || old.output_key != state.build_info_key(input.checkout))
            {
                state.clear_build_info(plan)?;
            }
        }
        if self.origin != Origin::CleanupOnly {
            state.apply(plan)?;
        }
        if state.no_emit && self.origin == Origin::Inspected {
            plan.snapshot(
                "typescript:noEmit",
                &state.options_key,
                state.build_info.iter().cloned().collect(),
            )?;
        }
        Ok(())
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

    fn missing_build_info(&self) -> bool {
        self.state.build_info.is_none()
    }

    fn can_reuse(&self, invocation: &str, compiler: &Installation, input: &Inspection<'_>) -> bool {
        let Some(identity) = &compiler.identity else {
            return false;
        };
        !input.prepared
            && input.sync.same_inputs()
            && self.invocation == invocation
            && self.verified_key() == Some(identity.key.as_str())
            && self.state.exists(input.checkout)
    }

    fn verified_key(&self) -> Option<&str> {
        match self.origin {
            Origin::Inspected => self.compiler_key.as_deref(),
            Origin::Declared | Origin::CleanupOnly => None,
        }
    }

    fn compatible_with(&self, current: &Self) -> bool {
        self.origin != Origin::CleanupOnly
            && current.origin != Origin::CleanupOnly
            && self.state.no_emit == current.state.no_emit
            && self.state.build_info == current.state.build_info
            && self.state.output_directories == current.state.output_directories
            && match (self.origin, current.origin) {
                (Origin::Inspected, Origin::Inspected) => {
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
