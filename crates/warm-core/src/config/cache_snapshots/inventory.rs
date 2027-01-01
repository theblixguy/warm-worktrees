mod version;

use rustix::fs::{AtFlags, CWD, Dir, Mode, OFlags, fstat, openat, readlinkat, statat};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, File, Permissions};
use std::io::BufWriter;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::{
    fd::{AsFd, BorrowedFd, OwnedFd},
    unix::ffi::OsStrExt,
};
use std::path::{Path, PathBuf};

use super::super::paths::{self, checked, metadata};
use crate::filesystem::cloning::{clone_entry, clone_tree, copy_directory_metadata};
use crate::filesystem::{self, batch};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use version::Version;

const SCAN_BATCH_SIZE: usize = 16;
const MIN_ENTRIES_PER_SCAN: usize = 2;

type Versions = BTreeMap<PathBuf, Version>;

/// The paths and metadata Warm compares with the last saved copy of a build cache.
///
/// For a directory, the inventory covers the directory itself and every entry beneath it.
/// The fingerprint combines their relative paths and filesystem metadata so Warm can detect
/// changes to the source cache during cloning.
pub(super) struct CacheInventory {
    pub(super) fingerprint: String,
    versions: Versions,
}

struct CacheEntry {
    path: PathBuf,
    version: Version,
    children: Vec<(PathBuf, Version)>,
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

impl CacheEntry {
    fn read(parent: BorrowedFd<'_>, name: &Path, path: PathBuf, version: Version) -> Result<Self> {
        let children = if version.is_directory() {
            let mut directory = Dir::new(open_directory(parent, name, &path, version)?)?;
            let names = child_names(&mut directory, &path)?;
            let fd = directory.fd()?;
            let versions = batch::map_with_min_batch_size(&names, MIN_ENTRIES_PER_SCAN, |child| {
                read_version(fd, child)
                    .with_context(|| format!("Inspecting {}", path.join(child).display()))
            })?;
            names.into_iter().zip(versions).collect()
        } else {
            Vec::new()
        };
        Ok(Self {
            path,
            version,
            children,
        })
    }

    fn visit(
        self,
        root: &Path,
        parent: BorrowedFd<'_>,
        name: &Path,
        record: &mut impl FnMut(&Path, Version) -> Result<()>,
    ) -> Result<()> {
        let path = &self.path;
        record(path, self.version)?;
        if matches!(self.version, Version::Symlink(_)) {
            let link = readlinkat(parent, name, Vec::new())?;
            let target = Path::new(OsStr::from_bytes(link.as_bytes()));
            ensure!(
                target.is_relative()
                    && paths::joined(path.parent().context("Missing link parent")?, target)
                        .starts_with(root)
                    && path.canonicalize()?.starts_with(root),
                "Cache contains a link outside its directory: {}",
                path.display()
            );
        }
        if !self.version.is_directory() {
            return Ok(());
        }
        let files_only = self
            .children
            .iter()
            .all(|(_, version)| matches!(version, Version::File(_)));
        if files_only {
            self.check_unchanged(parent, name)?;
            for (child, version) in &self.children {
                record(&path.join(child), *version)?;
            }
        } else {
            // Keep the directory open so a symlink can't redirect the next batch.
            let directory = open_directory(parent, name, path, self.version)?;
            let fd = directory.as_fd();
            for batch in self.children.chunks(SCAN_BATCH_SIZE) {
                let entries = batch::map_with_min_batch_size(
                    batch,
                    MIN_ENTRIES_PER_SCAN,
                    |(child, version)| Self::read(fd, child, path.join(child), *version),
                )?;
                for ((child, _), entry) in batch.iter().zip(entries) {
                    entry.visit(root, fd, child, record)?;
                }
            }
        }
        self.check_unchanged(parent, name)
    }

    fn check_unchanged(&self, parent: BorrowedFd<'_>, name: &Path) -> Result<()> {
        let current = read_version(parent, name)
            .with_context(|| format!("Inspecting {}", self.path.display()))?;
        ensure!(
            self.version == current,
            "Cache changed at {}",
            self.path.display()
        );
        Ok(())
    }
}

/// Returns a fingerprint of the cache path and any entries beneath it.
///
/// # Errors
///
/// Returns an error if Warm cannot inspect the cache or one of its entries.
pub(super) fn fingerprint(root: &Path) -> Result<String> {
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
    let version =
        read_version(CWD, root).with_context(|| format!("Inspecting {}", root.display()))?;
    let entry = CacheEntry::read(CWD, root, root.to_owned(), version)?;
    entry.visit(root, CWD, root, &mut |path, version| {
        let name = path.strip_prefix(root)?;
        serde_json::to_writer(&mut hash, &(name, &version))?;
        record(name, version);
        Ok(())
    })?;
    Ok(hex::encode(hash.into_inner()?.0.finalize()))
}

fn open_directory(
    parent: BorrowedFd<'_>,
    name: &Path,
    path: &Path,
    version: Version,
) -> Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = openat(parent, name, flags, Mode::empty())
        .with_context(|| format!("Opening {}", path.display()))?;
    ensure!(
        version == Version::from_metadata(&fstat(&fd)?)?,
        "Cache changed at {}",
        path.display()
    );
    Ok(fd)
}

fn child_names(directory: &mut Dir, path: &Path) -> Result<Vec<PathBuf>> {
    let mut names = Vec::new();
    for entry in directory {
        let entry = entry?;
        let child = OsStr::from_bytes(entry.file_name().to_bytes());
        if child == "." || child == ".." {
            continue;
        }
        ensure!(
            !child.eq_ignore_ascii_case(".git"),
            "Cache contains Git metadata: {}",
            path.display()
        );
        names.push(PathBuf::from(child));
    }
    names.sort_unstable();
    Ok(names)
}

fn read_version(parent: BorrowedFd<'_>, name: &Path) -> Result<Version> {
    let stat = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    Version::from_metadata(&stat)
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

#[cfg(test)]
mod tests {
    use super::{SCAN_BATCH_SIZE, scan_cache};
    use std::{fs, os::unix::fs::symlink, path::Path};

    #[test]
    fn replacing_a_pending_directory_with_an_external_link_stops_the_scan() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("cache");
        let pending = root.join("pending");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&pending).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(pending.join("file"), "cached").unwrap();
        fs::write(outside.join("file"), "private").unwrap();
        for name in ["a", "b", "c"] {
            fs::write(root.join(name), "").unwrap();
        }

        let result = scan_cache(&root, |name, _| {
            if name == Path::new("a") {
                fs::rename(&pending, temp.path().join("moved")).unwrap();
                symlink(&outside, &pending).unwrap();
            }
            assert_ne!(name, Path::new("pending/file"));
        });
        assert!(result.is_err());
    }

    #[test]
    fn replacing_an_active_directory_cannot_redirect_later_batches() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("cache");
        let active = root.join("active");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&active).unwrap();
        fs::create_dir_all(outside.join("last")).unwrap();
        for i in 0..SCAN_BATCH_SIZE {
            for dir in [&active, &outside] {
                fs::write(dir.join(i.to_string()), "").unwrap();
            }
        }
        fs::write(active.join("last"), "").unwrap();
        fs::write(outside.join("last/private"), "").unwrap();

        let result = scan_cache(&root, |name, _| {
            if name == Path::new("active/0") {
                fs::rename(&active, temp.path().join("moved")).unwrap();
                symlink(&outside, &active).unwrap();
            }
            assert_ne!(name, Path::new("active/last/private"));
        });
        assert!(result.is_err());
    }
}
