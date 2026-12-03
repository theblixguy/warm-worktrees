use super::{HistoryId, Report, entries};
use crate::{cli::Logging, filesystem, pool::BuildCheckoutId, repo::Repo};
use anyhow::Result;
use std::{
    fs::{self, File},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
};

/// An unpublished build report directory that Warm removes if the build abandons it.
pub(crate) struct Pending {
    dir: PathBuf,
    pub(crate) log: Option<File>,
}

impl Pending {
    /// Replaces any unfinished report for this checkout and opens a log for captured output.
    ///
    /// # Errors
    ///
    /// Returns an error if Warm cannot clear the previous directory or create the new report or
    /// log.
    pub(crate) fn start(repo: &Repo, checkout: &BuildCheckoutId, logging: Logging) -> Result<Self> {
        let root = repo.state.join("history");
        fs::create_dir_all(&root)?;

        let dir = Self::path(repo, checkout);
        filesystem::remove_private_tree(&dir)?;
        fs::DirBuilder::new().mode(0o700).create(&dir)?;

        let log = if logging == Logging::Raw {
            None
        } else {
            Some(
                File::options()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(dir.join("build.log"))?,
            )
        };
        Ok(Self { dir, log })
    }

    /// Makes the finished report visible in history and keeps the ten most recent entries.
    ///
    /// # Errors
    ///
    /// Writing or renaming the report can fail. A failure to prune history can occur after
    /// publication.
    pub(crate) fn publish(self, repo: &Repo, report: &Report) -> Result<()> {
        filesystem::write_json_contents(File::create_new(self.dir.join("report.json"))?, report)?;
        let root = repo.state.join("history");
        let id = HistoryId::new()?;
        fs::rename(&self.dir, root.join(id.name))?;
        for id in entries(&root)?.into_iter().skip(10) {
            match fs::remove_dir_all(root.join(id.name)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                other => other?,
            }
        }

        Ok(())
    }

    /// Locates the private history directory for a build that has yet to publish its report.
    pub(crate) fn path(repo: &Repo, checkout: &BuildCheckoutId) -> PathBuf {
        repo.state.join("history").join(format!(".{checkout}"))
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        let _ = filesystem::remove_private_tree(&self.dir);
    }
}
