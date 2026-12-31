use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::{CapturedOutput, PathVersion, version};
use crate::filesystem;
use crate::filesystem::cloning::{clone_tree, matching_metadata};
use crate::repo::Repo;
use crate::repo::path::RepositoryPath;

#[derive(Default)]
pub(super) struct Staging {
    root: Option<PathBuf>,
    entries: BTreeMap<RepositoryPath, Directory>,
}

enum Directory {
    MatchesCapture,
    Staged(PathBuf, PathVersion),
}

impl Staging {
    pub(super) fn prepare(
        repo: &Repo,
        checkout: &Path,
        products: &[CapturedOutput],
        copy_directory: impl Fn(&Path, &Path) -> Result<()>,
    ) -> Result<Self> {
        let mut staging = Self::default();
        let mut attempt = None;

        for output in products {
            let name = &output.name;
            let from = name.resolve(checkout)?;
            if !filesystem::metadata(&from)?.is_some_and(|m| m.is_dir()) {
                continue;
            }
            let expected = version(&from)?;
            if expected == output.before {
                staging
                    .entries
                    .insert(name.clone(), Directory::MatchesCapture);
                continue;
            }

            let dir = if let Some(path) = &attempt {
                path
            } else {
                let root = staging_root(repo, checkout)?;
                fs::DirBuilder::new().mode(0o700).create(&root)?;
                staging.root = Some(root.clone());
                attempt.insert(tempfile::TempDir::with_prefix_in("export-", root)?.keep())
            };
            let copy = dir.join(staging.entries.len().to_string());
            copy_directory(&from, &copy)?;

            staging
                .entries
                .insert(name.clone(), Directory::Staged(copy, expected));
        }

        Ok(staging)
    }

    pub(super) fn replacement(
        &self,
        output: &CapturedOutput,
        checkout: &Path,
        destination: &Path,
    ) -> Result<Option<PathVersion>> {
        match self.entries.get(&output.name) {
            Some(Directory::Staged(_, expected)) => Ok(Some(expected.clone())),
            Some(Directory::MatchesCapture) => {
                let from = output.name.resolve(checkout)?;
                if matching_metadata(&from, destination)? {
                    return Ok(None);
                }
                Ok(Some(output.before.clone()))
            }
            None => Ok(Some(version(&output.name.resolve(checkout)?)?)),
        }
    }

    /// Installs a staged product at the temporary export path or clones it from the checkout.
    ///
    /// # Errors
    ///
    /// Returns an error if the product cannot be moved or cloned into place.
    pub(super) fn stage(&self, name: &RepositoryPath, checkout: &Path, to: &Path) -> Result<()> {
        let Some(Directory::Staged(from, _)) = self.entries.get(name) else {
            return clone_tree(&name.resolve(checkout)?, to);
        };

        match fs::rename(from, to) {
            Ok(()) => Ok(()),
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => clone_tree(from, to),
            Err(e) => Err(io::Error::new(
                e.kind(),
                format!("Staging {}: {e}", name.as_ref().display()),
            )
            .into()),
        }
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if let Some(root) = &self.root
            && let Err(error) = filesystem::remove_private_tree(root)
        {
            eprintln!("warm: could not clear {}: {error:#}", root.display());
        }
    }
}

/// Removes directory products left behind by an interrupted export from this checkout.
///
/// # Errors
///
/// Returns an error if the checkout has no name or the staged files cannot be removed.
pub(crate) fn clear_export_staging(repo: &Repo, checkout: &Path) -> Result<()> {
    filesystem::remove_private_tree(&staging_root(repo, checkout)?)
}

fn staging_root(repo: &Repo, checkout: &Path) -> Result<PathBuf> {
    let name = checkout.file_name().context("Missing checkout name")?;
    Ok(repo.state.join(name).with_extension("output-staging"))
}
