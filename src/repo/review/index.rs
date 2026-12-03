use crate::filesystem::metadata;
use crate::repo::{CommitId, git, output, relative_path, source_files::FileStatus};
use anyhow::{Context, Result};
use std::{
    collections::HashSet,
    ffi::OsStr,
    io::{Seek, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::Command,
};

/// A disposable Git index for comparing worktree files without refreshing the user's index.
pub(super) struct ReviewIndex<'a> {
    root: &'a Path,
    temp: tempfile::TempDir,
}

#[derive(Default)]
struct WorkingEntries {
    additions: Vec<u8>,
    skipped_entries: Vec<u8>,
    skipped_names: Vec<u8>,
    other_additions: String,
}

impl<'a> ReviewIndex<'a> {
    /// Populates the temporary index from the trusted base commit.
    ///
    /// # Errors
    ///
    /// Returns an error if the temporary directory or the index cannot be created.
    pub(super) fn from_commit(root: &'a Path, hash: &CommitId) -> Result<Self> {
        let index = Self {
            root,
            temp: tempfile::tempdir()?,
        };
        output(index.command()?.args(["read-tree", hash.as_str()]))?;
        Ok(index)
    }

    /// Includes new files and preserves changes to files omitted from sparse checkouts.
    /// Returns descriptions of added entries that Git cannot include in the diff.
    ///
    /// # Errors
    ///
    /// Returns an error if Git's listing or an entry on disk cannot be read.
    pub(super) fn include_worktree(&self, paths: &[String]) -> Result<String> {
        let tracked = output(self.command()?.args(["ls-files", "-z", "--"]).args(paths))?;
        let base_files: HashSet<_> = tracked.split(|b| *b == 0).collect();
        let working = output(
            git(self.root)?
                .args([
                    "ls-files",
                    "-t",
                    "--stage",
                    "--others",
                    "--exclude-standard",
                    "-z",
                    "--",
                ])
                .args(paths),
        )?;
        let mut entries = WorkingEntries::default();
        for record in working.split(|b| *b == 0).filter(|s| !s.is_empty()) {
            entries.include(self.root, record, &base_files)?;
        }
        entries.apply(self)?;
        Ok(entries.other_additions)
    }

    /// Creates a Git command scoped to the temporary index.
    ///
    /// # Errors
    ///
    /// Returns an error if Git's repository environment cannot be isolated.
    pub(super) fn command(&self) -> Result<Command> {
        let mut cmd = git(self.root)?;
        cmd.env("GIT_INDEX_FILE", self.temp.path().join("index"))
            .args([
                "-c",
                "core.sparseCheckout=false",
                "-c",
                "core.ignoreStat=false",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
            ]);
        Ok(cmd)
    }
}

impl WorkingEntries {
    fn include(&mut self, root: &Path, record: &[u8], base_files: &HashSet<&[u8]>) -> Result<()> {
        let (tag, entry) = record
            .split_at_checked(2)
            .context("Invalid Git index entry")?;
        let status = FileStatus::from_tag(tag.trim_suffix(b" "));
        let file = if status == FileStatus::Untracked {
            entry
        } else {
            let tab = entry
                .iter()
                .position(|b| *b == b'\t')
                .context("Missing Git index path")?;
            let name = &entry[tab + 1..];
            // Git can omit a tracked file from a sparse checkout. Compare its indexed contents
            // with the base unless a file is actually present in the worktree.
            if status == FileStatus::SkipWorktree
                && metadata(&root.join(OsStr::from_bytes(name)))?.is_none()
            {
                self.skipped_entries.extend_from_slice(entry);
                self.skipped_entries.push(0);
                self.skipped_names.extend_from_slice(name);
                self.skipped_names.push(0);
                return Ok(());
            }
            name
        };
        if base_files.contains(file) {
            return Ok(());
        }
        let name = relative_path(std::str::from_utf8(file)?)?;
        match metadata(&root.join(name))? {
            Some(m) if m.is_file() || m.is_symlink() => {
                self.additions.extend_from_slice(file);
                self.additions.push(0);
            }
            Some(_) => {
                use std::fmt::Write as _;

                writeln!(
                    self.other_additions,
                    "Added entry: {}",
                    serde_json::to_string(name)?
                )?;
            }
            None => (),
        }
        Ok(())
    }

    fn apply(&self, index: &ReviewIndex<'_>) -> Result<()> {
        if !self.skipped_entries.is_empty() {
            index_input(
                index
                    .command()?
                    .args(["update-index", "-z", "--index-info"]),
                &self.skipped_entries,
            )?;
            index_input(
                index
                    .command()?
                    .args(["update-index", "--skip-worktree", "-z", "--stdin"]),
                &self.skipped_names,
            )?;
        }
        if !self.additions.is_empty() {
            index_input(
                index.command()?.args([
                    "add",
                    "--intent-to-add",
                    "--force",
                    "--pathspec-file-nul",
                    "--pathspec-from-file=-",
                ]),
                &self.additions,
            )?;
        }

        Ok(())
    }
}

fn index_input(command: &mut Command, input: &[u8]) -> Result<()> {
    let mut file = tempfile::tempfile()?;
    file.write_all(input)?;
    file.rewind()?;
    output(command.stdin(file))?;
    Ok(())
}
