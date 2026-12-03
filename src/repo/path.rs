use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::filesystem;

/// A repository-relative name that excludes parent traversal and Git metadata.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "PathBuf")]
pub(crate) struct RepositoryPath(PathBuf);

impl TryFrom<PathBuf> for RepositoryPath {
    type Error = anyhow::Error;

    fn try_from(path: PathBuf) -> Result<Self> {
        let name = validated(&path)?;
        Ok(Self(if path.as_os_str() == name.as_os_str() {
            path
        } else {
            name.to_owned()
        }))
    }
}

impl RepositoryPath {
    /// Joins this name to the worktree root and rejects any existing parent that is not a directory.
    ///
    /// # Errors
    ///
    /// Returns an error if an existing parent is a symlink, another kind of file or
    /// inaccessible.
    pub(crate) fn resolve(&self, root: &Path) -> Result<PathBuf> {
        resolve_parents(root, &self.0)
    }
}

impl AsRef<Path> for RepositoryPath {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

/// Validates a repository-relative name and returns it without trailing slashes.
///
/// # Errors
///
/// Returns an error for empty, absolute or traversing paths, NUL bytes or Git metadata components.
pub(crate) fn relative_path(s: &str) -> Result<&str> {
    let p = s.trim_end_matches('/');
    ensure!(
        !p.contains('\0')
            && p.split('/')
                .all(|c| !matches!(c, "" | "." | "..") && !c.eq_ignore_ascii_case(".git")),
        "Expected a repository-relative path, received {s:?}"
    );

    Ok(p)
}

/// Borrows the validated UTF-8 name of an entry relative to its worktree.
///
/// # Errors
///
/// Returns an error for an invalid name, including a path into Git metadata.
pub(crate) fn validated(path: &Path) -> Result<&Path> {
    Ok(Path::new(relative_path(
        path.to_str().context("Repository path is not UTF-8")?,
    )?))
}

/// Joins a validated name to the root and checks that its existing parents are directories.
///
/// # Errors
///
/// Returns an error for an invalid name, a symlink parent or an inaccessible parent.
pub(crate) fn resolve(root: &Path, name: &Path) -> Result<PathBuf> {
    resolve_parents(root, validated(name)?)
}

fn resolve_parents(root: &Path, name: &Path) -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let path = root.join(name);
        if path
            .parent()
            .is_some_and(|parent| parent == root || directory_without_symlinks(parent))
        {
            return Ok(path);
        }
    }

    let mut path = root.to_owned();
    let mut components = name.iter().peekable();

    while let Some(part) = components.next() {
        path.push(part);
        if components.peek().is_some() && filesystem::metadata(&path)?.is_some_and(|m| !m.is_dir())
        {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("Expected a directory at {}", path.display()),
            )
            .into());
        }
    }

    Ok(path)
}

#[cfg(target_os = "macos")]
fn directory_without_symlinks(path: &Path) -> bool {
    use rustix::fs::FileType;
    stat_without_following_symlinks(path)
        .is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::Directory)
}

/// Reads the final entry itself and rejects symlinks in its parent path.
///
/// # Errors
///
/// Returns the filesystem error if the path cannot be inspected under this constraint.
#[cfg(target_os = "macos")]
pub(crate) fn stat_without_following_symlinks(path: &Path) -> rustix::io::Result<rustix::fs::Stat> {
    use rustix::fs::{AtFlags, CWD, statat};

    // Use the value from sys/fcntl.h until rustix exposes this flag.
    const AT_SYMLINK_NOFOLLOW_ANY: AtFlags = AtFlags::from_bits_retain(0x0800);
    statat(CWD, path, AT_SYMLINK_NOFOLLOW_ANY)
}

/// Returns the lowercase, Unicode-normalised path Warm uses to compare repository names.
pub(crate) fn comparison_key(path: &Path) -> PathBuf {
    let mut key = String::new();
    write_comparison_key(&path.to_string_lossy(), &mut key);
    key.into()
}

/// Returns the first name that overlaps a path normalised by [`comparison_key`].
pub(crate) fn first_overlapping_name<'a>(
    mut names: impl Iterator<Item = &'a str>,
    comparison_keys: &[PathBuf],
) -> Option<&'a str> {
    let mut key = String::new();
    names.find(|name| {
        write_comparison_key(name, &mut key);
        comparison_keys
            .iter()
            .any(|path| overlaps(Path::new(&key), path))
    })
}

fn write_comparison_key(name: &str, key: &mut String) {
    key.clear();
    if name.is_ascii() {
        key.push_str(name);
        key.make_ascii_lowercase();
    } else {
        key.extend(name.nfd().flat_map(char::to_lowercase));
    }
}

/// Checks whether either path equals or contains the other, comparing whole components.
pub(crate) fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}
