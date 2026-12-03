mod parallel;

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

use super::{git, output};

const MIN_PARALLEL_FILES: usize = 4096;

/// Reads one worktree's files for cache selection and checkout synchronisation.
#[derive(Debug)]
pub(crate) struct SourceFiles<'a> {
    root: &'a Path,
    working: Option<FileListing>,
}

/// The files Git reports for a worktree.
#[derive(Debug)]
pub(crate) struct FileListing(String);

/// A worktree-relative path and its status in a Git file listing.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ListedFile<'a> {
    /// The path relative to the worktree root, with directory markers removed.
    pub(crate) path: &'a Path,
    /// Git's classification before Warm applies cache or mirror rules.
    pub(crate) status: FileStatus,
}

/// The kinds of entries Warm distinguishes when reading a Git file listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileStatus {
    /// A path recorded in the index.
    Tracked,
    /// An indexed entry Git can omit from a sparse checkout.
    SkipWorktree,
    /// An unignored path outside the index.
    Untracked,
    /// An unmerged entry or a staged deletion in a listing that includes `HEAD`.
    Unmerged,
}

impl FileStatus {
    /// Classifies a status tag from Git's `ls-files -t` output.
    pub(super) fn from_tag(tag: &[u8]) -> Self {
        match tag {
            b"?" => Self::Untracked,
            b"M" => Self::Unmerged,
            b"S" => Self::SkipWorktree,
            _ => Self::Tracked,
        }
    }
}

impl<'a> SourceFiles<'a> {
    /// Selects the worktree to read.
    pub(crate) fn new(root: &'a Path) -> Self {
        Self {
            root,
            working: None,
        }
    }

    /// Returns the root of the selected worktree.
    pub(crate) fn root(&self) -> &'a Path {
        self.root
    }

    /// Lists the paths to check for conflicts before retaining a cache.
    ///
    /// Includes paths removed from the index since HEAD.
    ///
    /// # Errors
    ///
    /// Returns an error if Git fails or produces an invalid listing.
    pub(crate) fn protected_paths(&mut self) -> Result<Vec<PathBuf>> {
        let listing = self.list(&["--with-tree=HEAD"], &[])?;
        let mut paths = Vec::new();
        let mut needs_index_listing = false;
        for entry in listing.entries() {
            let entry = entry?;
            needs_index_listing |= entry.status == FileStatus::Unmerged;
            paths.push(entry.path.to_owned());
        }
        // Git also marks staged deletions as unmerged when listing paths from HEAD.
        self.working = (!needs_index_listing).then_some(listing);
        Ok(paths)
    }

    /// Returns the tracked and unignored files in the worktree.
    ///
    /// Use the previous inventory's file count to size the scan, or pass zero
    /// when no inventory is available.
    ///
    /// # Errors
    ///
    /// Returns an error if Git fails or emits invalid UTF-8.
    pub(crate) fn worktree_files(self, previous_files: usize) -> Result<FileListing> {
        if let Some(listing) = self.working {
            return Ok(listing);
        }
        if previous_files >= MIN_PARALLEL_FILES
            && let Some(listing) = parallel::list(&self)?
        {
            return Ok(listing);
        }
        self.list(&[], &[])
    }

    fn list(&self, options: &[&str], scopes: &[&Path]) -> Result<FileListing> {
        let mut command = git(self.root)?;
        command.args(["ls-files", "-tcoz", "--deduplicate", "--exclude-standard"]);
        command.args(options);
        if !scopes.is_empty() {
            command.arg("--").args(scopes);
        }
        FileListing::read(&mut command)
    }
}

impl FileListing {
    /// Borrows paths and their status from the listing.
    ///
    /// An invalid entry yields an error.
    pub(crate) fn entries(&self) -> impl Iterator<Item = Result<ListedFile<'_>>> {
        self.0.split_terminator('\0').map(|record| {
            let (tag, path) = record.split_once(' ').context("Invalid Git file listing")?;
            let status = FileStatus::from_tag(tag.as_bytes());
            Ok(ListedFile {
                path: Path::new(path.trim_end_matches('/')),
                status,
            })
        })
    }

    fn read(command: &mut Command) -> Result<Self> {
        let records = String::from_utf8(output(command)?)
            .context("Git file listing contains invalid UTF-8")?;
        Ok(Self(records))
    }
}
