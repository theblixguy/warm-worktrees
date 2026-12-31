mod version;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Permissions};
use std::io::{self, BufWriter};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::super::paths::{self, checked, metadata};
use crate::config::Plan;
use crate::filesystem;
use crate::filesystem::cloning::{clone_entry, clone_tree, copy_directory_metadata};
use crate::repo::path::RepositoryPath;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use version::Version;

type Versions = BTreeMap<PathBuf, Version>;

/// Files present in an output directory before another command used the checkout.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OutputFiles(Vec<(RepositoryPath, Version)>);

/// The paths and metadata Warm compares with the last saved copy of a build cache.
///
/// For a directory, the inventory covers the directory itself and every entry beneath it.
/// The fingerprint combines their relative paths and filesystem metadata so Warm can detect
/// changes to the source cache during cloning.
pub(super) struct CacheInventory {
    pub(super) fingerprint: String,
    versions: Versions,
}

impl CacheInventory {
    /// Reads the cache fingerprint and the individual versions needed to update a saved copy.
    ///
    /// # Errors
    ///
    /// Returns an error if a path cannot be inspected or contains an unsupported entry.
    pub(super) fn read(root: &Path) -> Result<Self> {
        let mut versions = Versions::new();
        let fingerprint = scan_cache(root, |name, version| {
            versions.insert(name.to_owned(), version);
        })?;
        Ok(Self {
            fingerprint,
            versions,
        })
    }

    /// Prepares a saved copy of the cache, reusing files from the previous copy where
    /// possible.
    ///
    /// # Errors
    ///
    /// Returns an error if Warm cannot read the inventory or update the staged copy.
    pub(super) fn stage(&self, source: &Path, object: &Path) -> Result<()> {
        let data = object.join("data");
        let index = object.join("files.json.zst");
        let previous = read_index(&index)?;
        paths::remove(&index)?;
        if let Some(previous) = previous.filter(|_| data.is_dir() && self.is_directory()) {
            self.update(source, &data, &previous)?;
        } else {
            filesystem::remove_private_tree(&data)?;
            clone_tree(source, &data)?;
        }

        Ok(())
    }

    /// Writes the entry index for a staged directory so a later publication can reuse it.
    ///
    /// # Errors
    ///
    /// Returns an error if the index cannot be saved.
    pub(super) fn save(&self, object: &Path) -> Result<()> {
        if self.is_directory() {
            write_index(&object.join("files.json.zst"), &self.versions)?;
        }

        Ok(())
    }

    fn is_directory(&self) -> bool {
        self.versions
            .get(Path::new(""))
            .is_some_and(Version::is_directory)
    }

    fn update(&self, source: &Path, data: &Path, previous: &Versions) -> Result<()> {
        let mut directories = BTreeSet::new();
        for name in previous
            .keys()
            .filter(|p| !p.is_empty() && !self.versions.contains_key(*p))
        {
            let parent = name.parent().context("Missing cache parent")?;
            if self.versions.get(parent).is_some_and(Version::is_directory) {
                writable_parent(data, parent, &mut directories)?;
                filesystem::remove_private_tree(&checked(data, name)?)?;
            }
        }

        for (name, version) in &self.versions {
            if previous.get(name) == Some(version) {
                continue;
            }

            if name.is_empty() {
                directories.insert(name.clone());
                continue;
            }

            let old = previous.get(name);
            let directory = version.is_directory();

            if directory && old.is_some_and(Version::is_directory) {
                directories.insert(name.clone());
                continue;
            }

            let parent = name.parent().context("Missing cache parent")?;
            writable_parent(data, parent, &mut directories)?;

            let path = checked(data, name)?;
            filesystem::remove_private_tree(&path)?;
            if directory {
                fs::DirBuilder::new().mode(0o700).create(&path)?;
                directories.insert(name.clone());
            } else {
                clone_entry(&checked(source, name)?, &path)?;
            }
        }

        for name in directories.iter().rev() {
            copy_directory_metadata(&source.join(name), &data.join(name))?;
        }

        Ok(())
    }

    /// Removes changed or deleted files from the spare copy before Warm uses it again.
    ///
    /// # Errors
    ///
    /// Returns an error if Warm cannot read or update the spare copy.
    pub(super) fn trim(&self, object: &Path) -> Result<()> {
        let data = object.join("data");
        let index = object.join("files.json.zst");
        let Some(mut old) = read_index(&index)? else {
            return Ok(());
        };

        let root = Path::new("");
        let Some(root_version) = old.get(root) else {
            return Ok(());
        };

        if !self
            .versions
            .get(root)
            .is_some_and(|current| current.same_directory(root_version))
        {
            return Ok(());
        }

        let removed: Vec<_> = old
            .iter()
            .filter(|(name, version)| {
                matches!(version, Version::File(_)) && self.versions.get(*name) != Some(*version)
            })
            .map(|(p, _)| p.clone())
            .collect();

        if removed.is_empty() {
            return Ok(());
        }

        paths::remove(&index)?;
        let mut parents = BTreeSet::new();

        for name in removed {
            let parent = name.parent().context("Missing cache parent")?;
            writable_parent(&data, parent, &mut parents)?;
            fs::remove_file(checked(&data, &name)?)?;
            old.remove(&name);
        }

        for parent in parents {
            old.insert(parent, Version::TrimmedDirectory);
        }

        write_index(&index, &old)
    }
}

impl Plan<'_> {
    /// Records regular files beneath approved output directories.
    ///
    /// # Errors
    ///
    /// Returns an error for an unapproved path or an unreadable directory.
    pub fn output_files(&self, directories: &[PathBuf]) -> Result<OutputFiles> {
        let mut files = Vec::new();
        for directory in paths::outermost(directories) {
            self.require_output(&directory)?;
            let root = checked(self.checkout, &directory)?;
            if metadata(&root)?.is_some_and(|entry| entry.is_dir()) {
                for (name, version) in CacheInventory::read(&root)?.versions {
                    if matches!(version, Version::File(_)) {
                        files.push((directory.join(name).try_into()?, version));
                    }
                }
            }
        }
        Ok(OutputFiles(files))
    }

    /// Removes only recorded files that still have the same filesystem identity and version.
    ///
    /// # Errors
    ///
    /// Returns an error for an unapproved directory, an unsafe path or a failed removal.
    pub fn clear_unchanged(&self, directory: &Path, files: &OutputFiles) -> Result<()> {
        self.require_output(directory)?;
        for (name, version) in &files.0 {
            if !name.as_ref().starts_with(directory) {
                continue;
            }
            let path = name.resolve(self.checkout)?;
            if let Some(entry) = metadata(&path)?
                && entry.is_file()
                && Version::from_metadata(&path, &entry)? == *version
            {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }
}

/// Returns a fingerprint of the cache path and any entries beneath it.
///
/// # Errors
///
/// Returns an error if Warm cannot inspect the cache or one of its entries.
pub fn fingerprint(root: &Path) -> Result<String> {
    scan_cache(root, |_, _| {})
}

/// Checks whether the source cache changed while Warm was cloning it.
///
/// # Errors
///
/// Returns an error if the cache has changed or its fingerprint cannot be read.
pub(super) fn verify_unchanged(source: &Path, expected: &str) -> Result<()> {
    ensure!(
        fingerprint(source)? == expected,
        "Cache changed during cloning: {}",
        source.display()
    );
    Ok(())
}

fn scan_cache(root: &Path, mut record: impl FnMut(&Path, Version)) -> Result<String> {
    let mut hash = BufWriter::new(digest_io::IoWrapper(Sha256::new()));
    visit(root, root, &mut hash, &mut record)?;
    Ok(hex::encode(hash.into_inner()?.0.finalize()))
}

fn writable_parent(root: &Path, name: &Path, dirs: &mut BTreeSet<PathBuf>) -> Result<()> {
    let path = if name.is_empty() {
        root.to_owned()
    } else {
        checked(root, name)?
    };
    let m = fs::symlink_metadata(&path)?;
    ensure!(m.is_dir(), "Expected directory at {}", path.display());
    if m.mode() & 0o700 != 0o700 {
        fs::set_permissions(&path, Permissions::from_mode(m.mode() | 0o700))?;
    }

    dirs.insert(name.to_owned());
    Ok(())
}

fn visit(
    root: &Path,
    path: &Path,
    hash: &mut impl io::Write,
    record: &mut impl FnMut(&Path, Version),
) -> Result<()> {
    let m = fs::symlink_metadata(path)?;
    let version = Version::from_metadata(path, &m)?;
    let name = path.strip_prefix(root)?;
    serde_json::to_writer(&mut *hash, &(name, &version))?;
    record(name, version);
    if m.is_dir() {
        let mut children: Vec<_> = fs::read_dir(path)?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<io::Result<_>>()?;
        children.sort_unstable();
        for child in children {
            ensure!(
                !child.eq_ignore_ascii_case(".git"),
                "Cache contains Git metadata: {}",
                path.display()
            );
            visit(root, &path.join(child), hash, record)?;
        }
    } else if m.is_symlink() {
        let target = fs::read_link(path)?;
        ensure!(
            target.is_relative()
                && paths::joined(path.parent().context("Missing link parent")?, &target)
                    .starts_with(root)
                && path.canonicalize()?.starts_with(root),
            "Cache contains a link outside its directory: {}",
            path.display()
        );
    }

    Ok(())
}

fn read_index(path: &Path) -> Result<Option<Versions>> {
    if metadata(path)?.is_none() {
        return Ok(None);
    }

    let entries: Vec<(PathBuf, Version)> = filesystem::read_compressed_json(File::open(path)?)?;
    let mut versions = Versions::new();

    for (name, version) in entries {
        if !name.is_empty() {
            paths::normalize(&name)?;
        }
        ensure!(
            versions.insert(name, version).is_none(),
            "Duplicate cache inventory entry"
        );
    }

    Ok(Some(versions))
}

fn write_index(path: &Path, versions: &Versions) -> Result<()> {
    filesystem::write_compressed_json(path, &versions.iter().collect::<Vec<_>>())
}
