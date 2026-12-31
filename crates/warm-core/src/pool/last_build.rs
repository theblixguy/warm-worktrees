use super::BuildCheckoutId;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::config::Tools;
use crate::filesystem;
use crate::mirror::files;
use crate::repo::{CommitId, Repo};
use std::collections::BTreeMap;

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
    #[serde(flatten)]
    pub(crate) tools: BTreeMap<String, serde_json::Value>,
    pub(crate) source: PathBuf,
    pub(crate) commit: CommitId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) branch: Option<String>,
    /// Matches a command and its profile’s checkout inputs when choosing among available checkouts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) preference: Option<String>,
}

pub(super) struct Summary {
    pub(super) source: PathBuf,
    pub(super) commit: CommitId,
    pub(super) preference: Option<String>,
}

impl LastSuccessfulBuild {
    /// Locates the success record shared by build execution and pool inspection.
    pub(crate) fn path(repo: &Repo, checkout: &BuildCheckoutId) -> PathBuf {
        repo.state.join(checkout).with_extension("last-build.json")
    }

    pub(super) fn summary(repo: &Repo, id: &BuildCheckoutId) -> Result<Option<Summary>> {
        Ok(
            Self::open(repo, &Self::path(repo, id))?.map(|(record, _)| Summary {
                commit: record.commit,
                source: record.source,
                preference: record.preference,
            }),
        )
    }

    /// Reads a checkout's most recent success record, if present.
    ///
    /// # Errors
    ///
    /// Reports the file path if the record is unreadable or contains invalid build state.
    pub(crate) fn open(repo: &Repo, path: &Path) -> Result<Option<(Self, Tools)>> {
        let Some(mut last_build) = filesystem::read_json::<Self>(path)? else {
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

        let tools = repo
            .profiles
            .decode(std::mem::take(&mut last_build.tools))
            .with_context(|| path.display().to_string())?;
        Ok(Some((last_build, tools)))
    }
}
