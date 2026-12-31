mod compiler;
mod inspect;
mod outputs;
mod project;
mod settings;

use super::{
    Compiler, Plan,
    cache_snapshots::{CacheGroup, CacheScope},
    paths::{self, checked, metadata, overlaps},
};
use crate::{
    build::history::{Preparation, Reuse},
    repo::Repo,
};
use anyhow::Result;
use compiler::Installation;
use outputs::Outputs;
use project::Project;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CompilerInvocation {
    invocation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    config_key: Option<String>,
    #[serde(default)]
    origin: Origin,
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

impl Plan<'_> {
    /// Reapplies eligible cache paths and compiler settings from the checkout's previous build.
    ///
    /// # Errors
    ///
    /// Returns an error if Warm cannot verify the paths against the source worktree.
    pub(crate) fn resume(
        &mut self,
        repo: &Repo,
        inferred_retain: &[PathBuf],
        saved: Option<&CompilerInvocation>,
    ) -> Result<()> {
        if inferred_retain.iter().any(|p| !self.retain.contains(p)) {
            let source = paths::source_paths(&repo.source, paths::SourceKind::All)?;
            for p in inferred_retain {
                if self.retain.contains(p) {
                    continue;
                }
                let Ok(path) = checked(&repo.source, p) else {
                    continue;
                };

                if metadata(&path)?.is_some_and(|m| !m.is_dir())
                    || self
                        .config
                        .reset_paths()
                        .chain(&self.config.retain)
                        .chain(&self.config.include_ignored)
                        .chain(&source)
                        .any(|o| overlaps(p, o))
                {
                    continue;
                }

                self.retain.push(p.to_owned());
                self.inferred_retain.push(p.to_owned());
            }
        }

        let Some(saved) = saved else {
            return Ok(());
        };
        if self.compiler.is_some() {
            let exact = saved.invocation == self.invocation(repo)?;
            let cwd = repo.cwd.strip_prefix(&repo.source)?;
            if !exact && (saved.project.is_none() || !saved.same_directory(cwd)) {
                return Ok(());
            }
            if !saved.state.eligible(repo, self)? {
                return Ok(());
            }
            if exact && saved.origin != Origin::CleanupOnly {
                saved.state.apply(self);
            }
        }
        self.typescript = Some(saved.clone());
        Ok(())
    }

    pub(crate) fn inspect_compiler(
        &mut self,
        repo: &Repo,
        lease: &crate::pool::Lease,
        env: &BTreeMap<String, String>,
        reuse: &mut Reuse,
    ) -> Result<Vec<PathBuf>> {
        let checkout = &lease.path;
        let cwd = checkout.join(repo.cwd.strip_prefix(&repo.source)?);
        let Some((project, compiler)) = self.typescript_command(&cwd, checkout, env) else {
            // Another command can remove an output and leave the build info intact.
            if let Some(saved) = &mut self.typescript {
                saved.origin = Origin::CleanupOnly;
                saved.state.output_directories.clear();
            }
            return Ok(Vec::new());
        };

        let path = project.path.strip_prefix(checkout)?.to_owned();
        let previous = self.typescript.take();
        let previous = previous.filter(|saved| saved.project.as_ref().is_none_or(|p| p == &path));
        let invocation = self.invocation(repo)?;
        let settings = compiler.inspect(&cwd, &self.command[1..], env);
        let identity = compiler.identity;
        let settings = settings
            .inspect_err(|error| {
                reuse.compiler_inspection_error = Some(format!("{error:#}"));
            })
            .ok();
        let same_target = previous.as_ref().is_some_and(|old| {
            old.invocation == invocation || old.same_destinations(&project, &cwd, checkout)
        });
        let inspected = settings.is_some();
        let configs = if !inspected || identity.is_some() {
            project.config_files(checkout)
        } else {
            None
        };
        let state = match settings {
            Some(value) => settings::output_layout(checkout, &project.path, value).ok(),
            None => configs
                .as_ref()
                .and_then(|files| project.declared_layout(checkout, files)),
        };
        let Some(state) = state else {
            return self.clear_previous_outputs(checkout, previous.filter(|_| same_target));
        };
        if !state.eligible(repo, self)? {
            return self
                .clear_previous_outputs(checkout, previous.filter(|_| same_target && !inspected));
        }

        let origin = if inspected {
            Origin::Verified
        } else if identity.as_ref().is_some_and(|id| id.verified(&cwd, env)) {
            Origin::Declared
        } else {
            if same_target
                && previous
                    .as_ref()
                    .is_some_and(|old| !old.state.output_directories.is_empty())
            {
                return self.clear_previous_outputs(checkout, previous);
            }
            Origin::CleanupOnly
        };

        let config_key = configs
            .zip(identity)
            .and_then(|(files, identity)| files.key(checkout, &state, &identity.key));
        let current = CompilerInvocation {
            invocation,
            project: Some(path),
            config_key,
            state,
            origin,
        };
        current.prepare(checkout, previous.as_ref(), &reuse.preparation)?;
        if current.origin == Origin::CleanupOnly {
            // A wrapper can redirect the build. Only claim paths the command populates.
            if current.state.vacant(checkout) {
                self.typescript = Some(current);
            }
            return Ok(Vec::new());
        }
        current.state.apply(self);
        self.use_compiler_settings(repo, lease, current)
    }

    fn typescript_command(
        &self,
        cwd: &Path,
        checkout: &Path,
        env: &BTreeMap<String, String>,
    ) -> Option<(Project, Installation)> {
        let Compiler::TypeScript = self.compiler?;
        let project = Project::resolve(cwd, checkout, &self.command[1..])?;
        let compiler = Installation::resolve(&self.command[0], cwd, env)?;
        Some((project, compiler))
    }

    fn clear_previous_outputs(
        &mut self,
        checkout: &Path,
        previous: Option<CompilerInvocation>,
    ) -> Result<Vec<PathBuf>> {
        if let Some(mut saved) = previous {
            saved.state.clear(checkout)?;
            saved.origin = Origin::CleanupOnly;
            self.typescript = Some(saved);
        }
        Ok(Vec::new())
    }

    fn use_compiler_settings(
        &mut self,
        repo: &Repo,
        lease: &crate::pool::Lease,
        current: CompilerInvocation,
    ) -> Result<Vec<PathBuf>> {
        if current.state.no_emit && current.origin == Origin::Verified {
            self.typecheck_cache = CacheGroup {
                scope: CacheScope::Tool {
                    name: "typescript:noEmit".into(),
                    compatibility: Some(current.state.options_key.clone()),
                },
                paths: current.state.build_info.iter().cloned().collect(),
                ..CacheGroup::default()
            };
        }
        self.typescript = Some(current);
        if lease.created {
            self.typecheck_cache.restore(repo, &lease.path)
        } else {
            Ok(Vec::new())
        }
    }

    fn invocation(&self, repo: &Repo) -> Result<String> {
        Ok(serde_json::to_string(&(
            repo.cwd.strip_prefix(&repo.source)?,
            &self.command,
        ))?)
    }
}

impl CompilerInvocation {
    pub(crate) fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.config_key
                .iter()
                .chain(std::iter::once(&self.state.options_key))
                .all(|key| crate::mirror::files::is_sha256_digest(key)),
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

    pub(crate) fn recorded(mut self, checkout: &Path) -> Option<Self> {
        if self.origin == Origin::CleanupOnly {
            self.state.retain_observed(checkout);
            self.state.paths().next()?;
        }
        Some(self)
    }

    pub(crate) fn missing_build_info(&self) -> bool {
        self.state.build_info.is_none()
    }

    fn prepare(
        &self,
        checkout: &Path,
        previous: Option<&Self>,
        preparation: &[Preparation],
    ) -> Result<()> {
        let compatible = previous.is_some_and(|old| old.compatible_with(self));
        if !compatible && let Some(old) = previous {
            if old.invocation == self.invocation {
                old.state.clear(checkout)?;
            } else {
                old.state.clear_shared(checkout, &self.state)?;
            }
        }
        if self.origin == Origin::CleanupOnly {
            return Ok(());
        }
        if !self.state.no_emit && preparation_ran(preparation) {
            self.state.clear(checkout)?;
        } else if !compatible || !self.state.exists(checkout) {
            self.state.clear_build_info(checkout)?;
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

fn preparation_ran(steps: &[Preparation]) -> bool {
    steps.iter().any(|step| step.reason.is_some())
}
