use super::compiler::Installation;
use super::outputs::Outputs;
use super::project::Project;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use warm_core::config::{Inspection, Plan, paths};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CompilerInvocation {
    pub(super) invocation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) project: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) config_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) compiler_key: Option<String>,
    #[serde(default)]
    pub(super) origin: Origin,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) output_key: Option<String>,
    pub(super) state: Outputs,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Origin {
    #[default]
    #[serde(rename = "verified")]
    Inspected,
    Declared,
    CleanupOnly,
}

impl CompilerInvocation {
    pub(super) fn prepare(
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

    pub(super) fn validate(&self) -> Result<()> {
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

    pub(super) fn same_destinations(&self, project: &Project, cwd: &Path, checkout: &Path) -> bool {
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

    pub(super) fn missing_build_info(&self) -> bool {
        self.state.build_info.is_none()
    }

    pub(super) fn can_reuse(
        &self,
        invocation: &str,
        compiler: &Installation,
        input: &Inspection<'_>,
    ) -> bool {
        let Some(identity) = &compiler.identity else {
            return false;
        };
        !input.prepared
            && input.sync.same_inputs()
            && self.invocation == invocation
            && self.verified_key() == Some(identity.key.as_str())
            && self.state.exists(input.checkout)
    }

    pub(super) fn verified_key(&self) -> Option<&str> {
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

pub(super) fn command_key(plan: &Plan<'_>) -> Result<String> {
    Ok(serde_json::to_string(&(plan.subdir()?, plan.command()))?)
}
