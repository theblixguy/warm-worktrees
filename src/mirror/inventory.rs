use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Result, bail, ensure};
use sha2::{Digest, Sha256};

use super::cache::{SourceCache, SourceRecord};
use super::files::{ensure_outputs_untracked, head, run};
use super::{PathVersion, metadata::Entry};
use crate::filesystem::{self, batch};
use crate::repo::path::{resolve, validated};
use crate::repo::source_files::{FileListing, FileStatus, ListedFile, SourceFiles};
use crate::repo::{CommitId, git, worktrees};

const UNCACHED_SCAN_MIN_BATCH_SIZE: usize = 128;

/// The input versions, directories and nested repository revisions needed to reproduce a worktree.
#[derive(Default)]
pub(super) struct Inventory {
    pub files: BTreeMap<PathBuf, PathVersion>,
    pub directories: BTreeSet<PathBuf>,
    pub repositories: BTreeMap<PathBuf, CommitId>,
}

enum Input {
    File(PathBuf, SourceRecord),
    Directory { name: PathBuf, status: FileStatus },
}

impl Inventory {
    /// Inventories the worktree with the supplied exclusions and explicitly included ignored
    /// paths.
    ///
    /// # Errors
    ///
    /// Returns an error for a tracked exclusion or an input that Warm cannot inspect.
    pub(super) fn collect(root: &Path, excluded: &[PathBuf], included: &[PathBuf]) -> Result<Self> {
        Self::collect_cached(
            SourceFiles::new(root),
            excluded,
            included,
            &mut SourceCache::default(),
        )
    }

    /// Builds the mirror inventory and updates the caller's cache with the observed source
    /// versions.
    ///
    /// # Errors
    ///
    /// Returns an error if an exclusion overlaps tracked files or a required input cannot be read.
    pub(super) fn collect_cached(
        source: SourceFiles<'_>,
        excluded: &[PathBuf],
        included: &[PathBuf],
        cache: &mut SourceCache,
    ) -> Result<Self> {
        let root = source.root();
        let read_inputs = || -> Result<Self> {
            let mut inventory = Self::default();
            let mut linked = None;
            inventory.scan(
                root,
                Path::new(""),
                &source.worktree_files(cache.len())?,
                excluded,
                &mut linked,
                cache,
            )?;
            Ok(inventory)
        };
        let mut inventory = if excluded.is_empty() {
            read_inputs()?
        } else {
            let ((), inventory) =
                batch::try_join(|| ensure_outputs_untracked(root, excluded), read_inputs)?;
            inventory
        };
        for name in included {
            inventory.include(root, name, cache)?;
        }

        Ok(inventory)
    }

    fn scan(
        &mut self,
        root: &Path,
        prefix: &Path,
        listing: &FileListing,
        excluded: &[PathBuf],
        linked: &mut Option<BTreeSet<PathBuf>>,
        cache: &mut SourceCache,
    ) -> Result<()> {
        let files: Vec<_> = listing.entries().collect::<Result<_>>()?;
        let min_batch_size = if cache.is_empty() {
            UNCACHED_SCAN_MIN_BATCH_SIZE
        } else {
            batch::DEFAULT_MIN_BATCH_SIZE
        };
        let inputs = batch::map_with_min_batch_size(&files, min_batch_size, |file| {
            inspect(root, prefix, *file, excluded, cache)
        })?;

        for input in inputs.into_iter().flatten() {
            let (name, status) = match input {
                Input::File(name, record) => {
                    let digest = cache.record(&name, record);
                    self.files.insert(name, digest);
                    continue;
                }
                Input::Directory { name, status } => (name, status),
            };
            let from = resolve(root, &name)?;
            let nested = filesystem::metadata(&from.join(".git"))?.is_some();
            if nested && status == FileStatus::Untracked {
                if linked.is_none() {
                    *linked = Some(worktrees::roots(root)?.into_iter().collect());
                }
                if linked.as_ref().is_some_and(|paths| paths.contains(&from)) {
                    continue;
                }
            }

            self.directories.insert(name.clone());
            if nested {
                let reported = run(git(&from)?.args(["rev-parse", "--show-toplevel"]))?;
                ensure!(
                    Path::new(reported.trim_suffix('\n')) == from,
                    "Invalid nested checkout: {}",
                    from.display()
                );

                self.repositories.insert(name.clone(), head(&from)?);
                self.scan(
                    root,
                    &name,
                    &SourceFiles::new(&from).worktree_files(0)?,
                    excluded,
                    linked,
                    cache,
                )?;
            }
        }

        Ok(())
    }

    fn include(&mut self, root: &Path, name: &Path, cache: &mut SourceCache) -> Result<()> {
        let Some(entry) = Entry::inspect(root, name)? else {
            return Ok(());
        };

        if entry.is_dir() {
            self.directories.insert(name.to_owned());
            for entry in fs::read_dir(&entry.path)? {
                let next = name.join(entry?.file_name());
                if validated(&next).is_err() {
                    bail!(
                        "Declare files inside the repository rather than its Git metadata: {}",
                        name.display()
                    );
                }

                self.include(root, &next, cache)?;
            }
        } else {
            let record = cache.read(name, &entry)?;
            self.files
                .insert(name.to_owned(), cache.record(name, record));
        }

        Ok(())
    }

    /// Fingerprints the commit and the complete mirror inventory for reuse checks.
    ///
    /// # Errors
    ///
    /// Returns an error if an inventory entry cannot be encoded.
    pub(super) fn signature(&self, commit: &CommitId) -> Result<String> {
        let mut hash = BufWriter::new(digest_io::IoWrapper(Sha256::new()));
        hash.write_all(commit.as_str().as_bytes())?;

        for entry in &self.repositories {
            serde_json::to_writer(&mut hash, &entry)?;
        }

        for dir in &self.directories {
            serde_json::to_writer(&mut hash, dir)?;
        }

        for entry in &self.files {
            serde_json::to_writer(&mut hash, &entry)?;
        }

        Ok(hex::encode(hash.into_inner()?.0.finalize()))
    }
}

fn inspect(
    root: &Path,
    prefix: &Path,
    file: ListedFile<'_>,
    excluded: &[PathBuf],
    cache: &SourceCache,
) -> Result<Option<Input>> {
    let name = prefix.join(file.path);
    if excluded.iter().any(|p| name.starts_with(p)) {
        return Ok(None);
    }
    let entry = match Entry::inspect(root, &name) {
        Ok(Some(entry)) => entry,
        Ok(None) => return Ok(None),
        Err(error) if filesystem::is_not_a_directory(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    if entry.is_dir() {
        Ok(Some(Input::Directory {
            name,
            status: file.status,
        }))
    } else {
        let record = cache.read(&name, &entry)?;
        Ok(Some(Input::File(name, record)))
    }
}
