use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use warm_core::config::{
    Output, OutputFiles, Plan,
    paths::{self, checked, overlaps},
};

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
    pub(super) fn vacant(&self, checkout: &Path) -> bool {
        self.paths().all(|name| {
            let Ok(path) = checked(checkout, name) else {
                return false;
            };
            match paths::metadata(&path) {
                Ok(None) => true,
                Ok(Some(entry)) if entry.is_dir() && Some(name) != self.build_info.as_ref() => {
                    std::fs::read_dir(path).is_ok_and(|mut files| files.next().is_none())
                }
                _ => false,
            }
        })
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

    pub(super) fn fingerprint(&self, checkout: &Path) -> Option<String> {
        let versions = self
            .paths()
            .map(|name| {
                let path = checked(checkout, name).ok()?;
                paths::fingerprint(&path).ok()
            })
            .collect::<Option<Vec<_>>>()?;
        warm_core::config::hash_json(&versions).ok()
    }

    pub(super) fn has_outputs(&self, checkout: &Path) -> bool {
        self.paths()
            .any(|name| checked(checkout, name).is_ok_and(|path| path.try_exists().unwrap_or(true)))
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
            plan.clear(name)?;
        }
        Ok(())
    }

    pub(super) fn shares_directory(&self, other: &Self) -> bool {
        self.output_directories.iter().any(|old| {
            other
                .output_directories
                .iter()
                .any(|new| overlaps(old, new))
        })
    }

    pub(super) fn clear_shared(
        &self,
        plan: &Plan<'_>,
        current: &Self,
        suspended: Option<&OutputFiles>,
    ) -> Result<()> {
        if self.build_info == current.build_info {
            self.clear_build_info(plan)?;
        }
        for old in &self.output_directories {
            for new in &current.output_directories {
                if overlaps(old, new) {
                    let shared = if paths::within(old, new) { old } else { new };
                    if let Some(files) = suspended {
                        plan.clear_unchanged(shared, files)?;
                    } else {
                        plan.clear(shared)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn clear(&self, plan: &Plan<'_>) -> Result<()> {
        plan.clear_obsolete(&self.paths().cloned().collect::<Vec<_>>())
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
