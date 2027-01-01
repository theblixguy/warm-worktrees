use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;

use anyhow::Result;

use super::{FileListing, SourceFiles};
use crate::filesystem::batch;
use crate::repo::{git, path::comparison_key};

const MAX_ROOT_NAMES: usize = 64;
const MAX_SCOPE_NAMES: usize = 96;
const MAX_EXPANDED_DIRECTORIES: usize = 2;
const MIN_FILES_PER_SCAN: usize = 256;

/// The entries in a directory that a parallel scan must recheck before accepting its results.
struct DirectoryContents {
    path: PathBuf,
    names: BTreeSet<OsString>,
}

#[derive(Default)]
struct Scope {
    paths: BTreeSet<PathBuf>,
    tracked_files: usize,
}

impl DirectoryContents {
    fn read(worktree: &Path, path: PathBuf, limit: usize) -> io::Result<Option<Self>> {
        let names = fs::read_dir(worktree.join(&path))?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .filter(|entry| !matches!(entry, Ok(name) if name == ".git"))
            .take(limit + 1)
            .collect::<io::Result<BTreeSet<_>>>()?;
        Ok((names.len() <= limit).then_some(Self { path, names }))
    }

    fn read_subdirectory(worktree: &Path, path: &Path, limit: usize) -> Option<Self> {
        let directory = worktree.join(path);
        if !fs::symlink_metadata(&directory).is_ok_and(|metadata| metadata.is_dir()) {
            return None;
        }

        // Git can report a nested repository as a single entry at its parent.
        if !fs::symlink_metadata(directory.join(".git"))
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        {
            return None;
        }
        Self::read(worktree, path.to_owned(), limit).ok().flatten()
    }

    fn scopes(&self, indexed_paths: &[&Path]) -> Option<Vec<Scope>> {
        let mut indexed_names = HashMap::<&OsStr, usize>::new();
        for path in indexed_paths {
            if let Ok(relative) = path.strip_prefix(&self.path) {
                let name = relative.iter().next()?;
                *indexed_names.entry(name).or_default() += 1;
            }
        }

        // Keep spelling variants in one scan on case-insensitive filesystems.
        let mut scopes: BTreeMap<_, Scope> = BTreeMap::new();
        for (name, tracked_files) in indexed_names {
            let scope = scopes.entry(comparison_key(Path::new(name))).or_default();
            scope.paths.insert(self.path.join(name));
            scope.tracked_files += tracked_files;
        }
        for name in &self.names {
            let scope = scopes.entry(comparison_key(Path::new(name))).or_default();
            scope.paths.insert(self.path.join(name));
        }
        Some(scopes.into_values().collect())
    }

    fn matches_worktree(&self, worktree: &Path) -> bool {
        let contents = if self.path.as_os_str().is_empty() {
            Self::read(worktree, self.path.clone(), self.names.len())
                .ok()
                .flatten()
        } else {
            Self::read_subdirectory(worktree, &self.path, self.names.len())
        };
        contents.is_some_and(|current| current.names == self.names)
    }
}

/// Lists worktree files by scanning groups of paths in parallel.
///
/// Returns `Ok(None)` when the caller should scan the whole worktree in one pass. For example, a
/// directory used to divide the scan might gain or lose an entry while Git runs.
///
/// # Errors
///
/// Returns an error if the initial directory cannot be read or Git cannot produce a usable
/// listing.
pub(super) fn list(source: &SourceFiles<'_>) -> Result<Option<FileListing>> {
    let worktree = source.root();
    let Some(root) = DirectoryContents::read(worktree, PathBuf::new(), MAX_ROOT_NAMES)? else {
        return Ok(None);
    };
    if root.names.len() < 2 {
        return Ok(None);
    }

    let index = FileListing::read(git(worktree)?.args(["ls-files", "-tcz", "--deduplicate"]))?;
    let indexed_paths = index
        .entries()
        .map(|entry| entry.map(|file| file.path))
        .collect::<Result<Vec<_>>>()?;
    let Some(mut scopes) = root.scopes(&indexed_paths) else {
        return Ok(None);
    };
    if path_count(&scopes) > MAX_ROOT_NAMES {
        return Ok(None);
    }

    let mut expanded = Vec::new();
    while expanded.len() < MAX_EXPANDED_DIRECTORIES
        && let Some(directory) = split_dominant_scope(worktree, &indexed_paths, &mut scopes)
    {
        expanded.push(directory);
    }
    let max_scans = if expanded.is_empty() {
        2
    } else {
        batch::WORKER_COUNT
    };
    let Some(batches) = scan_batches(&mut scopes, max_scans) else {
        return Ok(None);
    };

    let listings = batch::map_with_min_batch_size(&batches, 1, |paths| source.list(&[], paths));
    if !root.matches_worktree(worktree)
        || expanded.iter().any(|dir| !dir.matches_worktree(worktree))
    {
        return Ok(None);
    }
    let mut merged = String::new();
    for listing in listings? {
        merged.push_str(&listing.0);
    }
    Ok(Some(FileListing(merged)))
}

fn split_dominant_scope(
    worktree: &Path,
    indexed_paths: &[&Path],
    scopes: &mut Vec<Scope>,
) -> Option<DirectoryContents> {
    let (position, largest) = scopes
        .iter()
        .enumerate()
        .max_by_key(|(_, scope)| scope.tracked_files)?;
    if largest.tracked_files <= indexed_paths.len() / 2 || largest.paths.len() != 1 {
        return None;
    }

    let remaining = MAX_SCOPE_NAMES + 1 - path_count(scopes);
    let directory =
        DirectoryContents::read_subdirectory(worktree, largest.paths.first()?, remaining)?;
    let children = directory.scopes(indexed_paths)?;
    if path_count(&children) > remaining {
        return None;
    }

    scopes.swap_remove(position);
    scopes.extend(children);
    Some(directory)
}

fn path_count(scopes: &[Scope]) -> usize {
    scopes.iter().map(|scope| scope.paths.len()).sum()
}

fn scan_batches(scopes: &mut [Scope], max_scans: usize) -> Option<Vec<Vec<&Path>>> {
    scopes.sort_by_key(|scope| Reverse(scope.tracked_files));
    let available = thread::available_parallelism().map_or(2, usize::from);
    (2..=max_scans.min(available))
        .rev()
        .find_map(|count| partition(scopes, count))
}

fn partition(scopes: &[Scope], count: usize) -> Option<Vec<Vec<&Path>>> {
    let mut batches = vec![(0, Vec::new()); count];
    for scope in scopes {
        let (tracked_files, paths) = batches.iter_mut().min_by_key(|(count, _)| *count)?;
        *tracked_files += scope.tracked_files;
        paths.extend(scope.paths.iter().map(PathBuf::as_path));
    }
    batches
        .into_iter()
        .map(|(count, paths)| (count >= MIN_FILES_PER_SCAN).then_some(paths))
        .collect()
}
