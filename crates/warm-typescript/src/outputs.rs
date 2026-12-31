use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use warm_core::config::{Output, Plan, paths::checked};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Outputs {
    pub(super) options_key: String,
    pub(super) build_info: Option<PathBuf>,
    pub(super) output_directories: Vec<PathBuf>,
    pub(super) no_emit: bool,
}

impl Outputs {
    pub(super) fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.output_directories.iter().chain(&self.build_info)
    }

    pub(super) fn eligible(&self, plan: &mut Plan<'_>) -> Result<bool> {
        if self
            .paths()
            .any(|p| p.iter().any(|c| c.eq_ignore_ascii_case("node_modules")))
        {
            return Ok(false);
        }
        plan.approve(
            self.output_directories
                .iter()
                .map(|p| Output::Directory(p))
                .chain(self.build_info.iter().map(|p| Output::File(p))),
        )
    }

    pub(super) fn retain_observed(&mut self, checkout: &Path) {
        self.output_directories.retain(|dir| {
            let Ok(path) = checked(checkout, dir) else {
                return false;
            };
            path.symlink_metadata().is_ok_and(|entry| entry.is_dir())
                && std::fs::read_dir(path)
                    .is_ok_and(|mut entries| matches!(entries.next(), Some(Ok(_))))
        });
        if !self.has_build_info(checkout) {
            self.build_info = None;
        }
    }

    pub(super) fn build_info_key(&self, checkout: &Path) -> Option<String> {
        let path = checked(checkout, self.build_info.as_ref()?).ok()?;
        if !path.symlink_metadata().ok()?.is_file() {
            return None;
        }
        warm_core::config::hash_json(&warm_core::mirror::file_identity(&path).ok()?).ok()
    }

    pub(super) fn exists(&self, checkout: &Path) -> bool {
        self.has_build_info(checkout)
            && self.output_directories.iter().all(|name| {
                checked(checkout, name)
                    .ok()
                    .and_then(|path| std::fs::symlink_metadata(path).ok())
                    .is_some_and(|entry| entry.is_dir())
            })
    }

    fn has_build_info(&self, checkout: &Path) -> bool {
        self.build_info
            .as_ref()
            .and_then(|name| checked(checkout, name).ok())
            .and_then(|path| std::fs::symlink_metadata(path).ok())
            .is_some_and(|entry| entry.is_file())
    }

    pub(super) fn clear_build_info(&self, plan: &Plan<'_>) -> Result<()> {
        if let Some(name) = &self.build_info {
            plan.clear_file(name)?;
        }
        Ok(())
    }

    pub(super) fn clear_products(&self, plan: &Plan<'_>) -> Result<bool> {
        let mut recorded = false;
        for directory in &self.output_directories {
            recorded |= plan.clear_unchanged(directory)?;
        }
        Ok(recorded)
    }

    pub(super) fn clear(&self, plan: &Plan<'_>) -> Result<()> {
        self.clear_products(plan)?;
        self.clear_build_info(plan)
    }

    pub(super) fn apply(&self, plan: &mut Plan<'_>) -> Result<()> {
        if self.no_emit {
            if let Some(file) = &self.build_info {
                plan.retain_output(file)?;
            }
        } else {
            for name in self.paths() {
                plan.reset_output(name)?;
            }
        }
        Ok(())
    }
}
