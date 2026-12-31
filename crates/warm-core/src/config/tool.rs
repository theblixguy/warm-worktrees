use super::{
    Config, Plan, Profiles,
    cache_snapshots::{CacheGroup, CacheScope},
    paths::{self, checked, metadata, overlaps},
};
use crate::mirror::CheckoutSync;
use anyhow::{Context, Result};
use serde_json::value::RawValue;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// A compiler's state for one checkout. Warm loads it before synchronisation.
pub trait ToolState {
    /// Restores compatible paths or invalidates state after a command switch.
    ///
    /// # Errors
    ///
    /// Returns an error if Warm cannot check the paths.
    fn resume(&mut self, plan: &mut Plan<'_>) -> Result<()>;

    /// Inspects the selected compiler after preparation.
    ///
    /// # Errors
    ///
    /// Returns an error if Warm cannot prepare the outputs.
    fn inspect(&mut self, plan: &mut Plan<'_>, input: Inspection<'_>) -> Result<InspectionResult>;

    /// Returns the state to save after a successful build.
    ///
    /// # Errors
    ///
    /// Returns an error if the state cannot be serialised.
    fn record(self: Box<Self>, checkout: &Path) -> Result<Option<Box<RawValue>>>;
}

/// The expected kind of an output relative to the checkout.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum Output<'a> {
    File(&'a Path),
    Directory(&'a Path),
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct SavedTool {
    pub(crate) name: String,
    pub(crate) state: Box<RawValue>,
}

#[derive(Default)]
pub(crate) struct Tools(BTreeMap<&'static str, Box<dyn ToolState>>);

/// The outcome of inspection when the build can proceed.
#[derive(Debug)]
#[non_exhaustive]
pub enum InspectionResult {
    Skipped,
    Reused,
    Inspected,
    Failed(String),
}

/// Inputs for a tool running in the prepared checkout.
#[derive(Debug)]
#[non_exhaustive]
pub struct Inspection<'a> {
    pub checkout: &'a Path,
    pub env: &'a BTreeMap<String, String>,
    pub sync: &'a CheckoutSync,
    pub prepared: bool,
}

impl Profiles {
    pub(crate) fn decode(&self, saved: Vec<SavedTool>) -> Result<Tools> {
        let mut tools = Tools::default();
        for SavedTool { name, state } in saved {
            let Some(compiler) = self.compiler(&name) else {
                continue;
            };
            anyhow::ensure!(
                !tools.0.contains_key(compiler.name),
                "Duplicate state for {name}"
            );
            tools
                .0
                .insert(compiler.name, (compiler.load)(Some(&state))?);
        }
        Ok(tools)
    }
}

impl Tools {
    pub(crate) fn resume(&mut self, plan: &mut Plan<'_>) -> Result<()> {
        for tool in self.0.values_mut() {
            tool.resume(plan)?;
        }
        Ok(())
    }

    pub(crate) fn inspect(
        &mut self,
        plan: &mut Plan<'_>,
        input: Inspection<'_>,
    ) -> Result<InspectionResult> {
        let Some(compiler) = plan.compiler else {
            return Ok(InspectionResult::Skipped);
        };
        let tool = match self.0.entry(compiler.name) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert((compiler.load)(None)?)
            }
        };
        tool.inspect(plan, input)
    }

    pub(crate) fn record(self, checkout: &Path) -> Result<Vec<SavedTool>> {
        let mut saved = Vec::new();
        for (name, tool) in self.0 {
            if let Some(value) = tool.record(checkout)? {
                saved.push(SavedTool {
                    name: name.into(),
                    state: value,
                });
            }
        }
        Ok(saved)
    }
}

impl Plan<'_> {
    /// Reapplies eligible cache paths from the checkout's previous build.
    ///
    /// # Errors
    ///
    /// Returns an error if Warm cannot verify the paths against the source worktree.
    pub(crate) fn resume(&mut self, inferred_retain: &[PathBuf]) -> Result<()> {
        let repo = self.repo;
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

        Ok(())
    }

    /// Returns the compiler selected by the matching profile.
    pub fn compiler(&self) -> Option<&str> {
        self.compiler.map(|compiler| compiler.name)
    }

    /// Returns the working directory relative to the project root.
    ///
    /// # Errors
    ///
    /// Returns an error for a working directory outside the project.
    pub fn subdir(&self) -> Result<&Path> {
        Ok(self.repo.cwd.strip_prefix(&self.repo.source)?)
    }

    /// Returns the command after applying the profile.
    pub fn command(&self) -> &[String] {
        &self.command
    }

    /// Requests a clean checkout outside the caches the profile can identify.
    pub fn discard_ignored(&mut self) {
        self.discard_ignored = true;
    }

    /// Checks a group of outputs against the worktree and configured caches.
    /// Only a group that passes every check can be cleared.
    ///
    /// # Errors
    ///
    /// Returns an error if the source worktree cannot be inspected.
    pub fn approve<'a>(&mut self, outputs: impl Iterator<Item = Output<'a>>) -> Result<bool> {
        let source = &self.repo.source;
        let working = paths::source_paths(source, paths::SourceKind::All)?;
        let mut group = Vec::new();
        for output in outputs {
            let name = output.path();
            let Ok(path) = checked(source, name) else {
                return Ok(false);
            };
            if self.config.overlaps_preserved_path(name)
                || metadata(&path)?.is_some_and(|entry| !output.matches_kind(&entry))
                || self.config.conflicts_with_worktree(name, &working)
            {
                return Ok(false);
            }
            group.push(name.to_owned());
        }
        self.approved.extend(group);
        Ok(true)
    }

    /// Removes an approved output from the leased checkout.
    ///
    /// # Errors
    ///
    /// Returns an error for an unapproved path, unsafe parent or failed removal.
    pub fn clear(&self, name: &Path) -> Result<()> {
        self.require_output(name)?;
        paths::remove(&checked(self.checkout, name)?)
    }

    /// Clears an obsolete output group. A file in place of a parent means
    /// the old output is gone.
    ///
    /// # Errors
    ///
    /// Returns an error for unapproved paths or failed removals.
    pub fn clear_obsolete(&self, names: &[PathBuf]) -> Result<()> {
        for name in paths::outermost(names) {
            self.require_output(&name)?;
            let result = match checked(self.checkout, &name) {
                Ok(path) => paths::remove(&path),
                Err(error) if crate::filesystem::is_not_a_directory(&error) => continue,
                Err(error) => Err(error),
            };
            result.with_context(|| format!("Clearing output {}", name.display()))?;
        }
        Ok(())
    }

    /// Retains the output across source changes.
    ///
    /// # Errors
    ///
    /// Returns an error for an unapproved path.
    pub fn retain_output(&mut self, name: &Path) -> Result<()> {
        self.require_output(name)?;
        if !self.retain.iter().any(|p| p == name) {
            self.retain.push(name.to_owned());
        }
        Ok(())
    }

    /// Clears the output when the build inputs change.
    ///
    /// # Errors
    ///
    /// Returns an error for an unapproved path.
    pub fn reset_output(&mut self, name: &Path) -> Result<()> {
        self.require_output(name)?;
        if !self.reset_on_change.iter().any(|p| p == name) {
            self.reset_on_change.push(name.to_owned());
        }
        Ok(())
    }

    /// Selects a snapshot compatible with this tool and its settings.
    ///
    /// # Errors
    ///
    /// Returns an error for an unapproved path.
    pub fn snapshot(&mut self, name: &str, key: &str, paths: Vec<PathBuf>) -> Result<()> {
        for path in &paths {
            self.require_output(path)?;
        }
        self.tool_cache = CacheGroup {
            scope: CacheScope::Tool {
                name: name.into(),
                compatibility: Some(key.to_owned()),
            },
            paths,
            ..CacheGroup::default()
        };
        Ok(())
    }

    pub(super) fn require_output(&self, name: &Path) -> Result<()> {
        anyhow::ensure!(
            self.approved.contains(name),
            "Unapproved output path {}",
            name.display()
        );
        Ok(())
    }

    pub(crate) fn restore_tool_cache(&self) -> Result<Vec<PathBuf>> {
        self.tool_cache.restore(self.repo, self.checkout)
    }
}

impl<'a> Output<'a> {
    fn path(self) -> &'a Path {
        match self {
            Self::File(path) | Self::Directory(path) => path,
        }
    }

    fn matches_kind(self, entry: &std::fs::Metadata) -> bool {
        match self {
            Self::File(_) => entry.is_file(),
            Self::Directory(_) => entry.is_dir(),
        }
    }
}

impl Config {
    fn overlaps_preserved_path(&self, name: &Path) -> bool {
        self.include_ignored
            .iter()
            .chain(&self.retain)
            .any(|other| overlaps(name, other))
    }

    fn conflicts_with_worktree(&self, name: &Path, working: &[PathBuf]) -> bool {
        if self.reset_paths().any(|root| name.starts_with(root)) {
            return false;
        }
        self.reset_paths()
            .chain(working)
            .any(|other| overlaps(name, other))
    }
}
