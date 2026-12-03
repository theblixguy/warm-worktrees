mod inspect;
mod settings;

use super::{
    Compiler, Plan,
    cache_snapshots::{CacheGroup, CacheScope},
    paths::{self, checked, metadata, overlaps},
};
use crate::repo::Repo;
use anyhow::{Context, Result};
use inspect::inspect;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The TypeScript command and verified output layout saved for checkout reuse.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CompilerInvocation {
    invocation: String,
    state: State,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct State {
    options_key: String,
    build_info: PathBuf,
    output_directories: Vec<PathBuf>,
    no_emit: bool,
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
        checkout: &Path,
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

        if let Some(Compiler::TypeScript) = self.compiler
            && let Some(saved) = saved
            && saved.invocation == self.invocation(repo)?
            && saved.state.eligible(repo, self)?
            && saved.state.exists(checkout)
        {
            saved.state.apply(self);
            self.typescript = Some(saved.clone());
        }

        Ok(())
    }

    /// Updates the plan with verified compiler paths and returns any restored type-check caches.
    ///
    /// # Errors
    ///
    /// Unsupported invocations skip inference. Errors inspecting eligible paths or clearing stale
    /// state can stop the build.
    pub(crate) fn inspect_compiler(
        &mut self,
        repo: &Repo,
        lease: &crate::pool::Lease,
        env: &BTreeMap<String, String>,
        preparation: &[crate::build::history::Preparation],
    ) -> Result<Vec<PathBuf>> {
        let checkout = &lease.path;
        match self.compiler {
            Some(Compiler::TypeScript) => (),
            None => return Ok(Vec::new()),
        }

        let cwd = checkout.join(repo.cwd.strip_prefix(&repo.source)?);

        let Ok(state) = inspect(checkout, &cwd, &self.command, env) else {
            self.typescript = None;
            return Ok(Vec::new());
        };

        if !state.eligible(repo, self)? {
            self.typescript = None;
            return Ok(Vec::new());
        }

        let changed = self
            .typescript
            .as_ref()
            .is_none_or(|t| t.state.options_key != state.options_key);

        if changed && let Some(previous) = &self.typescript {
            previous.state.clear(checkout)?;
        }

        if !state.no_emit && preparation.iter().any(|step| step.reason.is_some()) {
            state.clear(checkout)?;
        } else if changed {
            paths::remove(&checked(checkout, &state.build_info)?)?;
        }

        if state.no_emit {
            self.typecheck_cache = CacheGroup {
                scope: CacheScope::Tool {
                    name: "typescript:noEmit".into(),
                    compatibility: Some(state.options_key.clone()),
                },
                paths: vec![state.build_info.clone()],
                ..CacheGroup::default()
            };
        }

        state.apply(self);
        self.typescript = Some(CompilerInvocation {
            invocation: self.invocation(repo)?,
            state,
        });
        if lease.created {
            self.typecheck_cache.restore(repo, checkout)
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
    /// Checks the saved options fingerprint and the repository-relative compiler paths.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid fingerprint or path.
    pub(crate) fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            crate::mirror::files::is_sha256_digest(&self.state.options_key),
            "Invalid TypeScript options digest"
        );
        for path in self.state.paths() {
            paths::normalize(path)?;
        }

        Ok(())
    }
}

impl State {
    fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.output_directories
            .iter()
            .chain(std::iter::once(&self.build_info))
    }

    fn eligible(&self, repo: &Repo, plan: &Plan<'_>) -> Result<bool> {
        let working = paths::source_paths(&repo.source, paths::SourceKind::All)?;
        for p in self.paths() {
            if paths::normalize(p).is_err()
                || p.iter().any(|c| c.eq_ignore_ascii_case("node_modules"))
                || plan
                    .config
                    .include_ignored
                    .iter()
                    .chain(&plan.config.retain)
                    .any(|o| overlaps(p, o))
            {
                return Ok(false);
            }

            let Ok(path) = checked(&repo.source, p) else {
                return Ok(false);
            };

            if metadata(&path)?.is_some_and(|m| {
                if p == &self.build_info {
                    !m.is_file()
                } else {
                    !m.is_dir()
                }
            }) {
                return Ok(false);
            }

            if !plan.config.reset_paths().any(|r| p.starts_with(r))
                && plan
                    .config
                    .reset_paths()
                    .chain(&working)
                    .any(|o| overlaps(o, p))
            {
                return Ok(false);
            }
        }

        Ok(true)
    }

    fn exists(&self, checkout: &Path) -> bool {
        let regular = checked(checkout, &self.build_info)
            .ok()
            .and_then(|path| std::fs::symlink_metadata(path).ok());
        regular.is_some_and(|entry| entry.is_file())
            && self.output_directories.iter().all(|name| {
                checked(checkout, name)
                    .ok()
                    .and_then(|path| std::fs::symlink_metadata(path).ok())
                    .is_some_and(|entry| entry.is_dir())
            })
    }

    fn clear(&self, checkout: &Path) -> Result<()> {
        let names = self.paths().cloned().collect::<Vec<_>>();
        for name in paths::outermost(&names) {
            let result = match checked(checkout, &name) {
                Ok(path) => paths::remove(&path),
                Err(error) if crate::filesystem::is_not_a_directory(&error) => continue,
                Err(error) => Err(error),
            };
            result.with_context(|| format!("Clearing TypeScript output {}", name.display()))?;
        }

        Ok(())
    }

    fn apply(&self, plan: &mut Plan<'_>) {
        if self.no_emit {
            plan.retain.push(self.build_info.clone());
            paths::stable_unique(&mut plan.retain);
        } else {
            plan.reset_on_change.extend(self.paths().cloned());
            paths::stable_unique(&mut plan.reset_on_change);
        }
    }
}
