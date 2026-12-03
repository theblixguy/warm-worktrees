use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use rustix::fs::{AtFlags, CWD, FileType, Stat, statat};
use rustix::io::Errno;

use super::{PathVersion, version};
use crate::repo::path::resolve;

/// An inspected worktree entry whose path has been checked for symlink parents.
pub(super) struct Entry {
    pub(super) path: PathBuf,
    stat: Stat,
}

/// Filesystem metadata precise enough to reuse a regular file's recorded digest.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct FileKey(String);

impl Entry {
    /// Reads the entry itself without following its final symlink. A missing entry yields `None`.
    ///
    /// # Errors
    ///
    /// Returns an error for an unsafe path or a filesystem error other than a missing entry.
    pub(super) fn inspect(root: &Path, name: &Path) -> Result<Option<Self>> {
        #[cfg(target_os = "macos")]
        {
            let path = root.join(crate::repo::path::validated(name)?);
            if let Ok(stat) = crate::repo::path::stat_without_following_symlinks(&path) {
                return Ok(Some(Self { path, stat }));
            }
        }

        let path = resolve(root, name)?;
        Ok(symlink_stat(&path)?.map(|stat| Self { path, stat }))
    }

    /// Checks whether the inspected entry itself is a directory.
    pub(super) fn is_dir(&self) -> bool {
        FileType::from_raw_mode(self.stat.st_mode) == FileType::Directory
    }

    /// Fingerprints the contents, permissions and attributes that would be copied to the checkout.
    ///
    /// # Errors
    ///
    /// Returns an error for other entry kinds or if the file or link cannot be read.
    pub(super) fn input_version(&self) -> Result<PathVersion> {
        match FileType::from_raw_mode(self.stat.st_mode) {
            FileType::RegularFile => version::file_version(&self.path),
            FileType::Symlink => version::symlink_version(&self.path),
            _ => bail!("Unsupported file type at {}", self.path.display()),
        }
    }

    /// Returns a reusable key for a regular file with sufficiently precise change timestamps.
    pub(super) fn key(&self) -> Option<FileKey> {
        FileKey::from_stat(&self.stat)
    }
}

impl FileKey {
    /// Reads a saved key, treating an empty string as a request to verify the contents.
    pub(super) fn from_saved(value: String) -> Option<Self> {
        (!value.is_empty()).then_some(Self(value))
    }

    /// Borrows the key in the format used by saved inventories.
    pub(super) fn as_str(&self) -> &str {
        &self.0
    }

    fn from_stat(stat: &Stat) -> Option<Self> {
        let ctime = i128::from(stat.st_ctime) * 1_000_000_000 + i128::from(stat.st_ctime_nsec);
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || ctime % 1_000_000 == 0
        {
            return None;
        }
        let mtime = i128::from(stat.st_mtime) * 1_000_000_000 + i128::from(stat.st_mtime_nsec);
        Some(Self(format!(
            "v2:{}:{}:{}:{}:{mtime}:{ctime}",
            stat.st_dev, stat.st_ino, stat.st_size, stat.st_mode
        )))
    }
}

/// Reads a key suitable for a reuse check, returning `None` for missing or ineligible entries.
///
/// # Errors
///
/// Returns an error if the filesystem cannot inspect the entry.
pub(super) fn file_key(path: &Path) -> Result<Option<FileKey>> {
    Ok(symlink_stat(path)?.as_ref().and_then(FileKey::from_stat))
}

fn symlink_stat(path: &Path) -> io::Result<Option<Stat>> {
    match statat(CWD, path, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat)),
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
