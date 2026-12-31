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
    Verified,
    Declared,
    CleanupOnly,
}

struct TypeScript {
    previous: Option<CompilerInvocation>,
}

impl ToolState for TypeScript {
    fn resume(&mut self, plan: &mut Plan<'_>) -> Result<()> {
        let Some(mut saved) = self.previous.take() else {
            return Ok(());
        };
        if plan.compiler() == Some(COMPILER.name) {
            let exact = saved.invocation == invocation(plan)?;
            let cwd = plan.subdir()?;
            if !exact && (saved.project.is_none() || !saved.same_directory(cwd)) {
                return Ok(());
            }
            if !saved.state.eligible(plan)? {
                return Ok(());
            }
            if exact && saved.origin != Origin::CleanupOnly {
                saved.state.apply(plan)?;
            }
        } else {
            saved.invalidate_outputs();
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
                saved.invalidate_outputs();
            }
            return Ok(InspectionResult::Skipped);
        };

        let path = project.path.strip_prefix(checkout)?;
        let previous = self.previous.take();
        let mut previous =
            previous.filter(|saved| saved.project.as_ref().is_none_or(|p| p == path));

        if !prepared
            && sync.same_inputs()
            && let Some(identity) = &compiler.identity
        {
            let invocation = invocation(plan)?;
            if let Some(saved) =
                previous.take_if(|saved| saved.can_reuse(&invocation, identity, checkout))
            {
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
        self.prepare_outputs(plan, &input, project, settings, identity, previous)?;
        Ok(outcome)
    }

    fn record(self: Box<Self>, checkout: &Path) -> Result<Option<Box<RawValue>>> {
        Ok(self
            .previous
            .and_then(|inv| inv.recorded(checkout))
            .as_ref()
            .map(to_raw_value)
            .transpose()?)
    }
}

impl TypeScript {
    fn load(state: Option<&RawValue>) -> Result<Box<dyn ToolState>> {
        let previous = state
            .map(|raw| serde_json::from_str::<CompilerInvocation>(raw.get()))
            .transpose()?;
        if let Some(saved) = &previous {
            saved.validate()?;
        }
        Ok(Box::new(Self { previous }))
    }

    fn prepare_outputs(
        &mut self,
        plan: &mut Plan<'_>,
        input: &Inspection<'_>,
        project: Project,
        settings: Option<serde_json::Value>,
        identity: Option<Identity>,
        previous: Option<CompilerInvocation>,
    ) -> Result<()> {
        let checkout = input.checkout;
        let cwd = checkout.join(plan.subdir()?);
        let invocation = invocation(plan)?;
        let path = project.path.strip_prefix(checkout)?.to_owned();
        let same_target = previous.as_ref().is_some_and(|old| {
            old.invocation == invocation || old.same_destinations(&project, &cwd, checkout)
        });
        let inspected = settings.is_some();
        let Some((state, configs)) = project.outputs(checkout, settings, identity.as_ref()) else {
            return self.clear_previous_outputs(plan, previous.filter(|_| same_target));
        };
        if !state.eligible(plan)? {
            return self
                .clear_previous_outputs(plan, previous.filter(|_| same_target && !inspected));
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
            saved.state.clear(plan)?;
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
    fn invalidate_outputs(&mut self) {
        // Another command can remove an output and leave the build info intact.
        self.origin = Origin::CleanupOnly;
        self.state.output_directories.clear();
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

    fn same_directory(&self, cwd: &Path) -> bool {
        serde_json::from_str::<(PathBuf, serde::de::IgnoredAny)>(&self.invocation)
            .is_ok_and(|(directory, _)| directory == cwd)
    }

    fn same_destinations(&self, project: &Project, cwd: &Path, checkout: &Path) -> bool {
        let Ok((_, command)) =
            serde_json::from_str::<(serde::de::IgnoredAny, Vec<String>)>(&self.invocation)
        else {
            return false;
        };
        command
            .get(1..)
            .and_then(|args| Project::resolve(cwd, checkout, args))
            .is_some_and(|old| old.same_destinations(project))
    }

    fn recorded(mut self, checkout: &Path) -> Option<Self> {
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
                old.state.clear(plan)?;
            } else {
                old.state.clear_shared(plan, &self.state)?;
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
