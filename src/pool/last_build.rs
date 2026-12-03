use super::BuildCheckoutId;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::config::CompilerInvocation;
use crate::filesystem;
use crate::mirror::files;
use crate::repo::{CommitId, Repo};

/// The build state a checkout can reuse on its next run.
///
/// Warm removes this record before synchronising the checkout. It writes a new one after
/// the command succeeds and Warm finishes delivering outputs and saving caches.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LastSuccessfulBuild {
    /// Fingerprint of the commit and the source inputs copied or reused in the checkout.
    pub(crate) signature: String,
    /// Serialised build settings used to decide whether the checkout can keep its outputs.
    pub(crate) policy: String,
    #[serde(default)]
    pub(crate) outputs: Vec<PathBuf>,
    pub(crate) inferred_retain: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) typescript: Option<CompilerInvocation>,
    pub(crate) source: PathBuf,
    pub(crate) commit: CommitId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) branch: Option<String>,
    /// Matches a command and its profile’s checkout inputs when choosing among available checkouts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) preference: Option<String>,
}

impl LastSuccessfulBuild {
    /// Locates the success record shared by build execution and pool inspection.
    pub(crate) fn path(repo: &Repo, checkout: &BuildCheckoutId) -> PathBuf {
        repo.state.join(checkout).with_extension("last-build.json")
    }

    /// Reads a checkout's most recent success record, if present.
    ///
    /// # Errors
    ///
    /// Reports the file path if the record is unreadable or contains invalid build state.
    pub(crate) fn open(path: &Path) -> Result<Option<Self>> {
        let Some(last_build) = filesystem::read_json::<Self>(path)? else {
            return Ok(None);
        };
        ensure!(
            files::is_sha256_digest(&last_build.signature)
                && last_build
                    .preference
                    .as_ref()
                    .is_none_or(|value| files::is_sha256_digest(value)),
            "Invalid build record at {}",
            path.display()
        );

        if let Some(compiler) = &last_build.typescript {
            compiler
                .validate()
                .with_context(|| path.display().to_string())?;
        }

        Ok(Some(last_build))
    }
}
