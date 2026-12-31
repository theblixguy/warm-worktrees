use crate::{
    config::{
        Plan,
        paths::{self, checked, metadata, overlaps},
    },
    repo::Repo,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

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

    pub(super) fn eligible(&self, repo: &Repo, plan: &Plan<'_>) -> Result<bool> {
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
                if Some(p) == self.build_info.as_ref() {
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

    pub(super) fn vacant(&self, checkout: &Path) -> bool {
        self.paths().all(|name| {
            let Ok(path) = checked(checkout, name) else {
                return false;
            };
            match metadata(&path) {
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

    pub(super) fn clear_build_info(&self, checkout: &Path) -> Result<()> {
        if let Some(name) = &self.build_info {
            paths::remove(&checked(checkout, name)?)?;
        }
        Ok(())
    }

    pub(super) fn clear_shared(&self, checkout: &Path, current: &Self) -> Result<()> {
        if self.build_info == current.build_info {
            self.clear_build_info(checkout)?;
        }
        for old in &self.output_directories {
            for new in &current.output_directories {
                if overlaps(old, new) {
                    let shared = if paths::within(old, new) { old } else { new };
                    paths::remove(&checked(checkout, shared)?)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn clear(&self, checkout: &Path) -> Result<()> {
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

    pub(super) fn apply(&self, plan: &mut Plan<'_>) {
        if self.no_emit {
            plan.retain.extend(self.build_info.iter().cloned());
            paths::stable_unique(&mut plan.retain);
        } else {
            plan.reset_on_change.extend(self.paths().cloned());
            paths::stable_unique(&mut plan.reset_on_change);
        }
    }
}
