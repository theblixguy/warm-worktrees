mod product;

use product::ExportPaths;
use std::fmt;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::files::{ensure_outputs_untracked, head, verify_revision};
use super::staging::Staging;
use super::{CapturedOutput, PathVersion, version};
use crate::filesystem;
use crate::repo::{CommitId, Repo, path::RepositoryPath, worktrees};

/// Distinguishes requested build products from edits to source files during export and recovery.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Purpose {
    BuildOutputs,
    SourceEdits,
}

/// An export path with the source version it may replace and the version to install.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Product {
    pub(super) name: RepositoryPath,
    pub(super) before: PathVersion,
    pub(super) after: PathVersion,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Transaction {
    id: TransactionId,
    source: PathBuf,
    build_revision: CommitId,
    purpose: Purpose,
    committed: bool,
    products: Vec<Product>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(try_from = "String")]
struct TransactionId(String);

impl TryFrom<String> for TransactionId {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.len() == 36 && Uuid::parse_str(&value).is_ok() {
            Ok(Self(value))
        } else {
            Err("expected a hyphenated export transaction UUID")
        }
    }
}

impl fmt::Display for TransactionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Installs the products under a recovery journal while the caller holds the repository lock.
///
/// # Errors
///
/// Returns an error if staging or installation fails. An interrupted export may need recovery.
pub(super) fn publish(
    repo: &Repo,
    checkout: &Path,
    revision: &CommitId,
    purpose: Purpose,
    products: Vec<Product>,
    staging: &Staging,
    unchanged: &[&CapturedOutput],
) -> Result<()> {
    let mut tx = Transaction {
        id: TransactionId(Uuid::new_v4().to_string()),
        source: repo.source.clone(),
        build_revision: revision.clone(),
        purpose,
        committed: false,
        products,
    };

    let journal = repo.state.join("export.json");
    filesystem::write_json(&journal, &tx)?;

    let result = (|| -> Result<()> {
        for (index, product) in tx.products.iter().enumerate() {
            let paths = ExportPaths::new(&tx, index, product)?;
            fs::create_dir_all(paths.parent()?)?;
            DirBuilder::new().mode(0o700).create(&paths.temp)?;
            if product.after != PathVersion::Absent {
                staging.stage(&product.name, checkout, &paths.stage())?;
                ensure!(
                    version(&paths.stage())? == product.after,
                    "{} changed while exporting: {}",
                    if purpose == Purpose::BuildOutputs {
                        "Build output"
                    } else {
                        "Source file"
                    },
                    product.name.as_ref().display()
                );
            }
        }

        verify_revision(&tx.source, &tx.build_revision)?;
        for (index, product) in tx.products.iter().enumerate() {
            ExportPaths::new(&tx, index, product)?.install(product)?;
        }

        if !unchanged.is_empty() {
            verify_revision(&tx.source, &tx.build_revision)?;
            for output in unchanged {
                output.verify_unchanged(&tx.source, checkout)?;
            }
            ensure_outputs_untracked(&tx.source, unchanged.iter().map(|output| &output.name))?;
        }
        verify_revision(&tx.source, &tx.build_revision)?;
        tx.committed = true;
        filesystem::write_json(&journal, &tx)
    })();

    match (result, recover(repo)) {
        (Err(original), Err(rollback)) => bail!("{original:#}\nRecovery failed: {rollback:#}"),
        (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
        (Ok(()), Ok(())) => Ok(()),
    }
}

/// Finishes cleanup or rolls back an interrupted export while the caller holds the repository
/// lock.
///
/// # Errors
///
/// Returns an error if the journal is invalid or recovery could overwrite an unverified edit.
pub(crate) fn recover(repo: &Repo) -> Result<()> {
    let journal = repo.state.join("export.json");
    let file = match fs::File::open(&journal) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    let tx: Transaction = serde_json::from_reader(std::io::BufReader::new(file))
        .with_context(|| format!("Invalid export journal {}", journal.display()))?;
    ensure!(
        worktrees::roots(&repo.source)?.contains(&tx.source),
        "Restore the exporting worktree before recovery: {}",
        tx.source.display()
    );

    if tx.purpose == Purpose::BuildOutputs {
        ensure_outputs_untracked(&tx.source, tx.products.iter().map(|p| &p.name))?;
    }

    let wrong_revision = !tx.committed
        && tx.purpose == Purpose::SourceEdits
        && head(&tx.source)? != tx.build_revision;

    for (index, product) in tx.products.iter().enumerate() {
        let paths = ExportPaths::new(&tx, index, product)?;
        let Some(info) = filesystem::metadata(&paths.temp)? else {
            continue;
        };
        ensure!(
            info.is_dir(),
            "Expected an export directory at {}",
            paths.temp.display()
        );

        if let Some(entry) = filesystem::metadata(&paths.publishing())? {
            ensure!(
                entry.is_dir(),
                "Expected an export directory at {}",
                paths.publishing().display()
            );
            ensure!(
                !wrong_revision,
                "Return {} to commit {} before recovering source edits with warm status.",
                tx.source.display(),
                tx.build_revision
            );
        }

        if !tx.committed {
            paths.rollback(product)?;
        }

        filesystem::remove_private_tree(&paths.temp)?;
    }

    fs::remove_file(journal)?;
    Ok(())
}
