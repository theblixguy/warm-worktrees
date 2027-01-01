use std::{fs, path::Path};

use anyhow::{Context, Result, ensure};

use super::{Repo, git};
use crate::{config::Config, filesystem};

impl Repo {
    /// Creates a linked worktree at `destination` and restores missing caches that
    /// both worktrees list in `copyToNewCheckouts`.
    ///
    /// Pass `branch` to create a branch at `revision`. If you omit both, Git
    /// uses the directory name as the branch name.
    ///
    /// # Errors
    ///
    /// Returns an error if Warm cannot create the worktree, check out its files
    /// or restore its caches. If an error occurs after Git registers the worktree,
    /// Warm leaves the worktree and branch in place.
    pub fn add_worktree(
        &self,
        destination: &Path,
        branch: Option<&str>,
        revision: Option<&str>,
    ) -> Result<()> {
        let destination = self.cwd.join(destination);
        if let Some(entry) = filesystem::metadata(&destination)? {
            ensure!(
                entry.is_dir() && fs::read_dir(&destination)?.next().is_none(),
                "Worktree path is occupied: {}",
                destination.display()
            );
        }
        let parent = destination
            .parent()
            .context("Missing worktree parent")?
            .canonicalize()?;
        ensure!(
            !parent.starts_with(&self.source),
            "Choose a path outside the source worktree"
        );
        self.require_cloning_to(&parent)?;

        let config = Config::load(self)?;
        self.register_worktree(&destination, branch, revision)?;

        config
            .restore_editing(self, &destination)
            .with_context(|| {
                format!(
                    "Restoring caches in new worktree at {}",
                    destination.display()
                )
            })?;
        Ok(())
    }

    fn register_worktree(
        &self,
        destination: &Path,
        branch: Option<&str>,
        revision: Option<&str>,
    ) -> Result<()> {
        let mut add = git(&self.source)?;
        add.args(["worktree", "add"]);
        if let Some(name) = branch {
            add.args(["-b", name]);
        }
        let status = add
            .arg("--")
            .arg(destination)
            .args(revision)
            .status()
            .context("Starting git worktree add")?;
        ensure!(status.success(), "git worktree add failed with {status}");

        Ok(())
    }
}
