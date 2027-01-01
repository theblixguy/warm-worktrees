use super::{Config, arguments::executable_names, hash_json, paths, profile::applicable};
use crate::{
    mirror::{CheckoutSync, PathVersion},
    repo::Repo,
};
use anyhow::Result;
use std::path::Path;

impl Config {
    /// Computes a key for finding a checkout that built with the same command and source inputs.
    ///
    /// Returns `None` if the profile has no checkout inputs or Warm cannot read their versions.
    ///
    /// # Errors
    ///
    /// Returns an error if the working directory lies outside the source worktree or the preference
    /// key cannot be encoded.
    pub(crate) fn checkout_preference_from_source(
        &self,
        repo: &Repo,
        command: &[String],
    ) -> Result<Option<String>> {
        self.preference(repo, command, |name| {
            let path = paths::checked(&repo.source, name)?;
            match paths::metadata(&path)? {
                Some(entry) if entry.is_file() => Ok(Some(paths::file_version(&path)?)),
                Some(_) => anyhow::bail!("Expected a regular checkout input"),
                None => Ok(None),
            }
        })
    }

    /// Computes the checkout preference from the inputs recorded for the build.
    ///
    /// # Errors
    ///
    /// Returns an error if the working directory lies outside the source worktree or the recorded
    /// inputs cannot be encoded.
    pub(crate) fn checkout_preference_from_sync(
        &self,
        repo: &Repo,
        command: &[String],
        sync: &CheckoutSync,
    ) -> Result<Option<String>> {
        self.preference(repo, command, |name| Ok(sync.input_version(name).cloned()))
    }

    fn preference(
        &self,
        repo: &Repo,
        command: &[String],
        mut version_of: impl FnMut(&Path) -> Result<Option<PathVersion>>,
    ) -> Result<Option<String>> {
        let Some(executable) = command.first() else {
            return Ok(None);
        };

        let names = executable_names(repo.profiles, &repo.source, &repo.cwd, executable);
        let Some(profile) =
            applicable(&self.profiles, &names).filter(|profile| profile.matches(command))
        else {
            return Ok(None);
        };

        let Some(inputs) = &profile.checkout_inputs else {
            return Ok(None);
        };

        let mut versions = Vec::new();
        for input in inputs {
            let Ok(version) = version_of(input) else {
                return Ok(None);
            };
            versions.push((input, version));
        }

        let invocation = (
            &profile.executable,
            repo.cwd.strip_prefix(&repo.source)?,
            &command[1..],
        );
        Ok(Some(hash_json(&(invocation, versions))?))
    }
}
