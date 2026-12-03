use std::path::{Path, PathBuf};

use super::{
    CheckoutSync, PathVersion,
    files::{ensure_outputs_untracked, verify_revision},
    staging::Staging,
    symbols,
    transaction::{Product, Purpose, publish, recover},
    version,
    writeback::{WriteBack, source_changes},
};
use crate::repo::{Repo, path::RepositoryPath};
use anyhow::{Result, ensure};

/// The version of a requested output in the source worktree when its build joined the queue.
#[derive(Debug)]
pub(crate) struct CapturedOutput {
    pub(super) name: RepositoryPath,
    before: PathVersion,
}

/// Controls whether changes the build made to its inputs can be returned to the source worktree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceEdits {
    Publish,
    KeepInCheckout,
}

/// Expands CLI output and symbol requests into the products to return to the worktree.
///
/// # Errors
///
/// Returns an error if a requested binary has an invalid repository-relative path.
pub(crate) fn requested_outputs(outputs: &[PathBuf], binaries: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut names = outputs.to_owned();
    for binary in binaries {
        let (product, bundle) = symbols::paths(binary)?;
        names.extend([product, bundle]);
    }

    Ok(names)
}

/// Records the source versions of requested outputs before a build enters the queue.
///
/// # Errors
///
/// Returns an error for tracked outputs, invalid paths or entries Warm cannot fingerprint.
pub(crate) fn capture_outputs(repo: &Repo, outputs: &[PathBuf]) -> Result<Vec<CapturedOutput>> {
    ensure_outputs_untracked(&repo.source, outputs)?;
    outputs
        .iter()
        .cloned()
        .map(|name| {
            let name = RepositoryPath::try_from(name)?;
            let before = version(&name.resolve(&repo.source)?)?;
            Ok(CapturedOutput { name, before })
        })
        .collect()
}

/// Publishes build products and returns a write-back report when the caller requests source edits.
///
/// Product delivery precedes write-back, so products can be available even if write-back later
/// fails.
///
/// # Errors
///
/// Returns an error for missing products, a changed source revision or a failure to stage or
/// publish outputs.
pub(crate) fn deliver(
    repo: &Repo,
    checkout: &Path,
    sync: &CheckoutSync,
    outputs: &[CapturedOutput],
    binaries: &[PathBuf],
    source_edits: SourceEdits,
) -> Result<Option<WriteBack>> {
    symbols::generate(checkout, &repo.source, binaries)?;
    if outputs.is_empty() && source_edits == SourceEdits::KeepInCheckout {
        return Ok(None);
    }

    let staging = Staging::prepare(repo, checkout, outputs)?;
    let _lock = crate::pool::lock(repo)?;
    recover(repo)?;
    verify_revision(&repo.source, &sync.commit)?;
    if !outputs.is_empty() {
        ensure_outputs_untracked(&repo.source, outputs.iter().map(|output| &output.name))?;

        let mut products = Vec::with_capacity(outputs.len());
        for CapturedOutput { name, before } in outputs {
            let after = match staging.version(name) {
                Some(v) => v.to_owned(),
                None => version(&name.resolve(checkout)?)?,
            };
            ensure!(
                after != PathVersion::Absent,
                "Build did not produce {}",
                name.as_ref().display()
            );
            ensure!(
                version(&name.resolve(&repo.source)?)? == *before,
                "Output changed during build: {}",
                name.as_ref().display()
            );

            products.push(Product {
                name: name.clone(),
                before: before.clone(),
                after,
            });
        }

        publish(
            repo,
            checkout,
            &sync.commit,
            Purpose::BuildOutputs,
            products,
            &staging,
        )?;
    }

    if source_edits == SourceEdits::KeepInCheckout {
        return Ok(None);
    }

    verify_revision(&repo.source, &sync.commit)?;
    let (products, changes) = source_changes(repo, checkout, sync)?;

    if !products.is_empty() {
        publish(
            repo,
            checkout,
            &sync.commit,
            Purpose::SourceEdits,
            products,
            &Staging::default(),
        )?;
    }

    for path in &changes.written {
        eprintln!("warm: updated {}", path.display());
    }

    for path in &changes.conflicts {
        eprintln!(
            "warm: kept concurrent or incompatible source edit at {}",
            path.display()
        );
    }

    Ok(Some(changes))
}
