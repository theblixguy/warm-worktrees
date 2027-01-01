use super::BuildCheckoutId;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::config::{SavedTool, Tools};
use crate::filesystem;
use crate::mirror::files;
use crate::repo::{CommitId, Repo};
use serde_json::value::RawValue;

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
    pub(crate) has_output_manifest: Option<bool>,
    pub(crate) inferred_retain: Vec<PathBuf>,
    pub(crate) source: PathBuf,
    pub(crate) commit: CommitId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) branch: Option<String>,
    /// Matches a command and its profile’s checkout inputs when choosing among available checkouts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) preference: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    #[serde(flatten)]
    build: LastSuccessfulBuild,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tools: Vec<SavedTool>,
    // Older Warm binaries read this field at the top level.
    #[serde(skip_serializing_if = "Option::is_none")]
    typescript: Option<Box<RawValue>>,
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

    pub(crate) fn save(self, path: &Path, mut tools: Vec<SavedTool>) -> Result<()> {
        let typescript = tools
            .iter()
            .position(|tool| tool.name == "typescript")
            .map(|index| tools.remove(index).state);
        filesystem::write_json(
            path,
            &Record {
                build: self,
                tools,
                typescript,
            },
        )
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
        let Some(Record {
            build,
            mut tools,
            typescript,
        }) = filesystem::read_json::<Record>(path)?
        else {
            return Ok(None);
        };
        ensure!(
            files::is_sha256_digest(&build.signature)
                && build
                    .preference
                    .as_ref()
                    .is_none_or(|value| files::is_sha256_digest(value)),
            "Invalid build record at {}",
            path.display()
        );

        if let Some(state) = typescript {
            tools.push(SavedTool {
                name: "typescript".into(),
                state,
            });
        }
        let tools = repo
            .profiles
            .decode(tools)
            .with_context(|| path.display().to_string())?;
        Ok(Some((build, tools)))
    }
}

#[test]
fn a_tool_named_commit_cannot_replace_the_git_revision() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("last-build.json");
    let commit = "a".repeat(40);
    let build = LastSuccessfulBuild {
        signature: "b".repeat(64),
        policy: String::new(),
        outputs: Vec::new(),
        has_output_manifest: Some(false),
        inferred_retain: Vec::new(),
        source: directory.path().to_owned(),
        commit: commit.parse().unwrap(),
        branch: None,
        preference: None,
    };
    let tool = SavedTool {
        name: "commit".into(),
        state: serde_json::value::to_raw_value(&42).unwrap(),
    };
    build.save(&path, vec![tool]).unwrap();
    let record: Record = filesystem::read_json(&path).unwrap().unwrap();
    assert_eq!(record.build.commit.as_str(), commit);
    assert_eq!(record.tools[0].name, "commit");
    assert_eq!(record.tools[0].state.get(), "42");
}
