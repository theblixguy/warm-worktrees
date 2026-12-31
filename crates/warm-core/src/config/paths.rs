pub use super::cache_snapshots::inventory::fingerprint;
pub use crate::filesystem::metadata;
pub(super) use crate::filesystem::{read_json, remove, write_json};
pub(super) use crate::mirror::version as file_version;
pub use crate::repo::path::resolve as checked;
use crate::repo::path::{comparison_key, validated};
use crate::repo::{git, output};
use anyhow::Result;
use std::collections::BTreeSet;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

/// Selects tracked paths alone or tracked paths together with unignored worktree files.
#[derive(Clone, Copy)]
pub(super) enum SourceKind {
    All,
    Tracked,
}

/// Checks a repository-relative name and strips trailing slashes.
///
/// # Errors
///
/// Returns an error for an invalid path or a path into Git metadata.
pub fn normalize(path: &Path) -> Result<PathBuf> {
    Ok(validated(path)?.to_owned())
}

/// Joins a path to a root and resolves dot components without reading the filesystem.
pub fn joined(root: &Path, path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in root.join(path).components() {
        match part {
            Component::CurDir => (),
            Component::ParentDir => {
                result.pop();
            }
            _ => result.push(part.as_os_str()),
        }
    }

    result
}

/// Checks whether either path contains the other under Warm's case and Unicode comparison rules.
pub fn overlaps(a: &Path, b: &Path) -> bool {
    let a = comparison_key(a);
    let b = comparison_key(b);
    a.starts_with(&b) || b.starts_with(&a)
}

/// Keeps the first occurrence of each path and drops paths beneath another entry.
pub(super) fn outermost(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut distinct = paths.to_vec();
    stable_unique(&mut distinct);
    distinct
        .iter()
        .filter(|p| {
            !distinct
                .iter()
                .any(|parent| parent != *p && p.starts_with(parent))
        })
        .cloned()
        .collect()
}

/// Removes duplicates while preserving the order of the first occurrences.
pub fn stable_unique<T: Ord + Clone>(items: &mut Vec<T>) {
    let mut seen = BTreeSet::new();
    items.retain(|item| seen.insert(item.clone()));
}

/// Lists paths across the worktree, including tracked paths removed from the index since `HEAD`.
///
/// # Errors
///
/// Returns an error if Git cannot produce the listing.
pub(super) fn source_paths(root: &Path, kind: SourceKind) -> Result<Vec<PathBuf>> {
    source_paths_under(root, kind, [])
}

/// Restricts the source listing to the given literal paths. Empty roots select the whole worktree.
///
/// # Errors
///
/// Returns an error if Git cannot produce the listing.
pub(super) fn source_paths_under<'a>(
    root: &Path,
    kind: SourceKind,
    roots: impl IntoIterator<Item = &'a std::ffi::OsStr>,
) -> Result<Vec<PathBuf>> {
    let mut cmd = git(root)?;
    cmd.args(["ls-files", "-cz", "--deduplicate", "--with-tree=HEAD"]);
    if matches!(kind, SourceKind::All) {
        cmd.args(["-o", "--exclude-standard"]);
    }

    cmd.arg("--").args(roots);
    Ok(output(&mut cmd)?
        .split(|b| *b == 0)
        .filter(|v| !v.is_empty())
        .map(|v| PathBuf::from(std::ffi::OsStr::from_bytes(v)))
        .collect())
}

/// Checks whether the first path equals or lies beneath the second after case and Unicode
/// normalisation.
pub fn within(a: &Path, b: &Path) -> bool {
    comparison_key(a).starts_with(comparison_key(b))
}
