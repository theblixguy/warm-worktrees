use super::{
    Plan,
    paths::{checked, metadata, outermost},
};
use crate::{
    filesystem,
    mirror::file_identity,
    pool::BuildCheckoutId,
    repo::{Repo, path::RepositoryPath},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(Debug, Default)]
pub(super) struct Products {
    owned: BTreeMap<String, OutputFiles>,
    before: Option<(Vec<PathBuf>, OutputFiles)>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct OutputFiles(BTreeMap<RepositoryPath, Directory>);

#[derive(Debug, Serialize, Deserialize)]
struct Directory {
    identity: Option<(u64, u64)>,
    files: BTreeMap<String, String>,
}

impl Plan<'_> {
    /// Records the files in approved directories before the command runs. Returns
    /// whether all the compiler's previously recorded files there are intact.
    ///
    /// # Errors
    ///
    /// Returns an error if the command has no compiler or a directory is unapproved or unreadable.
    pub fn track_outputs(&mut self, directories: &[PathBuf]) -> Result<bool> {
        for dir in directories {
            self.require_output(dir)?;
        }
        let compiler = self.compiler().context("No compiler selected")?;
        let before = OutputFiles::read(self.checkout, directories)?;
        let intact = self
            .products
            .owned
            .get(compiler)
            .is_some_and(|files| files.intact(directories, &before));
        self.products.before = Some((directories.to_vec(), before));
        Ok(intact)
    }

    /// Removes the compiler's unchanged files from an approved directory.
    /// Returns whether the compiler had recorded outputs there.
    ///
    /// # Errors
    ///
    /// Returns an error for an unapproved directory, an unsafe path or a failed removal.
    pub fn clear_unchanged(&self, directory: &Path) -> Result<bool> {
        self.require_output(directory)?;
        let compiler = self.compiler().context("No compiler selected")?;
        let Some(files) = self.products.owned.get(compiler) else {
            return Ok(false);
        };
        let mut recorded = false;
        for (dir, entries) in files.0.iter().rev() {
            if !dir.as_ref().starts_with(directory) {
                continue;
            }
            recorded = true;
            let root = dir
                .resolve(self.checkout)
                .with_context(|| format!("Clearing output {}", dir.as_ref().display()))?;
            let Some(info) = metadata(&root)?.filter(fs::Metadata::is_dir) else {
                continue;
            };
            for entry in fs::read_dir(&root)? {
                let entry = entry?;
                if let Some(version) = entry
                    .file_name()
                    .to_str()
                    .and_then(|name| entries.files.get(name))
                    && entry.file_type()?.is_file()
                    && file_identity(&entry.path())? == *version
                {
                    fs::remove_file(entry.path())?;
                }
            }
            if entries.identity == Some((info.dev(), info.ino()))
                && let Err(error) = fs::remove_dir(root)
                && error.kind() != ErrorKind::DirectoryNotEmpty
            {
                return Err(error.into());
            }
        }
        Ok(recorded)
    }

    pub(crate) fn load_outputs(&mut self, id: &BuildCheckoutId) -> Result<bool> {
        let path = output_manifest_path(self.repo, id);
        let file = match fs::File::open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err).with_context(|| format!("Opening {}", path.display())),
        };
        self.products.owned = filesystem::read_compressed_json(file)
            .with_context(|| format!("Reading {}", path.display()))?;
        Ok(true)
    }

    pub(crate) fn save_outputs(&mut self, id: &BuildCheckoutId) -> Result<bool> {
        let mut changed = false;
        if let Some((directories, before)) = self.products.before.take() {
            let compiler = self.compiler.context("No compiler selected")?;
            self.products
                .owned
                .entry(compiler.name.into())
                .or_default()
                .update(self.checkout, &directories, &before)?;
            changed = true;
        }
        self.products.owned.retain(|_, files| {
            let count = files.0.len();
            files.0.retain(|dir, _| {
                dir.resolve(self.checkout)
                    .is_ok_and(|path| path.symlink_metadata().is_ok_and(|entry| entry.is_dir()))
            });
            changed |= count != files.0.len();
            !files.0.is_empty()
        });
        let present = !self.products.owned.is_empty();
        if changed {
            let path = output_manifest_path(self.repo, id);
            if present {
                filesystem::write_compressed_json(&path, &self.products.owned)?;
            } else {
                filesystem::remove(&path)?;
            }
        }
        Ok(present)
    }
}

impl OutputFiles {
    /// Checks that every recorded product in these directories is present and unchanged.
    fn intact(&self, directories: &[PathBuf], current: &Self) -> bool {
        self.0.iter().all(|(dir, entries)| {
            !directories
                .iter()
                .any(|root| dir.as_ref().starts_with(root))
                || current.0.get(dir).is_some_and(|now| {
                    entries
                        .files
                        .iter()
                        .all(|(name, id)| now.files.get(name) == Some(id))
                })
        })
    }

    fn update(&mut self, checkout: &Path, directories: &[PathBuf], before: &Self) -> Result<()> {
        let mut after = Self::read(checkout, directories)?;
        for (dir, entries) in &mut after.0 {
            let original = before.0.get(dir);
            let owned = self.0.get(dir);
            if original.is_some_and(|dir| dir.identity == entries.identity)
                && owned.is_none_or(|dir| dir.identity != entries.identity)
            {
                entries.identity = None;
            }
            entries.files.retain(|name, id| {
                original.and_then(|dir| dir.files.get(name)) != Some(id)
                    || owned.and_then(|dir| dir.files.get(name)) == Some(id)
            });
        }
        self.0.retain(|dir, _| {
            !directories
                .iter()
                .any(|root| dir.as_ref().starts_with(root))
        });
        self.0.extend(
            after
                .0
                .into_iter()
                .filter(|(_, dir)| dir.identity.is_some() || !dir.files.is_empty()),
        );
        Ok(())
    }

    fn read(checkout: &Path, directories: &[PathBuf]) -> Result<Self> {
        let mut result = Self::default();
        let mut pending = outermost(directories);
        while let Some(dir) = pending.pop() {
            let root = checked(checkout, &dir)?;
            let Some(info) = metadata(&root)?.filter(fs::Metadata::is_dir) else {
                continue;
            };
            let mut files = BTreeMap::new();
            for entry in fs::read_dir(&root)? {
                let entry = entry?;
                let kind = entry.file_type()?;
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if name.eq_ignore_ascii_case(".git") {
                    continue;
                }
                if kind.is_dir() {
                    pending.push(dir.join(name));
                } else if kind.is_file() {
                    files.insert(name, file_identity(&entry.path())?);
                }
            }
            result.0.insert(
                dir.try_into()?,
                Directory {
                    identity: Some((info.dev(), info.ino())),
                    files,
                },
            );
        }
        Ok(result)
    }
}

pub(crate) fn output_manifest_path(repo: &Repo, id: &BuildCheckoutId) -> PathBuf {
    repo.state.join(id).with_extension("outputs.json.zst")
}
