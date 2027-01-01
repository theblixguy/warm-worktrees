mod cache;
mod cleanup;
mod copy;
mod export;
pub(crate) mod files;
mod ignored;
mod inventory;
mod metadata;
mod staging;
mod symbols;
mod transaction;
mod version;
mod writeback;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use crate::filesystem;
use crate::pool::{BuildCheckoutId, Lease};
use crate::repo::path::{overlaps, resolve};
use crate::repo::{Checkout, CommitId, Repo, git, source_files::SourceFiles};
use cache::{Manifest, SourceCache};
pub use files::is_sha256_digest;
use files::run;
use inventory::Inventory;
use metadata::file_key;
pub(crate) use version::{PathVersion, version};

pub(crate) use export::{CapturedOutput, SourceEdits, capture_outputs, deliver, requested_outputs};
pub(crate) use staging::clear_export_staging;
pub(crate) use transaction::recover;
pub(crate) use writeback::WriteBack;

/// Controls which paths survive checkout synchronisation.
#[derive(Debug, Default)]
pub(crate) struct MirrorPolicy<'a> {
    /// Build paths to keep when reusing the checkout.
    pub(crate) retain: &'a [PathBuf],
    /// Ignored paths to mirror from the source worktree.
    pub(crate) include_ignored: &'a [PathBuf],
    /// The input signature of a reusable checkout, if available.
    pub(crate) previous_signature: Option<&'a str>,
    pub(crate) discard_ignored: bool,
    /// Paths to keep when there is no reusable checkout signature.
    pub(crate) keep_on_reset: &'a [PathBuf],
    /// Cache paths to clear when the source inputs or commit change.
    pub(crate) reset_on_change: &'a [PathBuf],
}

/// Records the synchronised inputs and the changes made to the checkout.
#[derive(Debug)]
pub struct CheckoutSync {
    /// A fingerprint of the source commit and the mirrored inputs.
    pub(crate) signature: String,
    pub(crate) same_inputs: bool,
    /// The number of input files and symbolic links copied into the checkout.
    pub(crate) copied: usize,
    /// The number of input files and symbolic links reused from the checkout.
    pub(crate) unchanged: usize,
    /// Retained cache paths for the build report, with a trailing slash for directories.
    pub(crate) kept: Vec<String>,
    /// Cache paths removed after a change to the source inputs or commit.
    pub(crate) cleared: Vec<PathBuf>,
    records: BTreeMap<PathBuf, PathVersion>,
    excluded: Vec<PathBuf>,
    commit: CommitId,
}

impl CheckoutSync {
    /// Returns whether the checkout matches the inputs of the last successful build.
    pub fn same_inputs(&self) -> bool {
        self.same_inputs
    }

    /// Returns whether the mirror copied or reused a regular file at this path.
    pub fn contains_file(&self, path: &Path) -> bool {
        matches!(self.input_version(path), Some(PathVersion::File(_)))
    }

    /// Returns the recorded version if the path was part of the mirrored inputs.
    pub(crate) fn input_version(&self, path: &Path) -> Option<&PathVersion> {
        self.records.get(path)
    }
}

/// Returns a file identity that changes when Warm detects a new version.
///
/// # Errors
///
/// Returns an error if file metadata or contents cannot be read.
pub fn file_identity(path: &Path) -> Result<String> {
    match file_key(path)? {
        Some(key) => Ok(key.as_str().to_owned()),
        None => Ok(version::file_version(path)?.to_string()),
    }
}

/// Synchronises a leased build checkout with the source worktree and records its inputs.
///
/// The file listing must describe `repo.source`.
///
/// # Errors
///
/// Returns an error if Git cannot reset the checkout, a retained path conflicts with
/// tracked files or Warm cannot read, clone or record the inputs. An error can leave
/// a partially synchronised checkout.
pub(crate) fn sync(
    repo: &Repo,
    lease: &Lease,
    source: SourceFiles<'_>,
    policy: &MirrorPolicy<'_>,
) -> Result<CheckoutSync> {
    let checkout = &lease.path;
    let commit = repo
        .head
        .as_ref()
        .context("Create an initial commit in this checkout before using it with Warm")?;
    let source_manifest = repo.admin.join("warm-inputs.json.zst");
    let mut cache = SourceCache::open(&source_manifest)?;
    let inventory =
        Inventory::collect_cached(source, policy.retain, policy.include_ignored, &mut cache)?;
    cache.finish(&source_manifest, &inventory.files)?;

    let signature = inventory.signature(commit)?;
    let manifest_path = manifest_path(repo, &lease.id);
    let read_manifest = || Manifest::open(&manifest_path);
    let read_registration = || Checkout::discover(checkout);
    let large_reused_checkout = policy.previous_signature.is_some()
        && inventory.files.len() > filesystem::batch::DEFAULT_MIN_BATCH_SIZE;
    let (manifest, registration) = if large_reused_checkout {
        filesystem::batch::try_join(read_manifest, read_registration)?
    } else {
        (read_manifest()?, read_registration()?)
    };
    let index_path = registration.admin.join("index");
    let mut index = file_key(&index_path)?;
    let index_matches = index.is_some() && manifest.index == index;

    if !index_matches
        || manifest.commit.as_ref() != Some(commit)
        || registration.head.as_ref() != Some(commit)
    {
        run(git(checkout)?.args(["reset", "--mixed", "--no-refresh", commit.as_str()]))?;
        index = file_key(&index_path)?;
    }

    let same_inputs = policy.previous_signature == Some(signature.as_str());
    let reused_ignored = (same_inputs && !policy.discard_ignored).then_some(policy.include_ignored);
    let mut kept_paths =
        cleanup::clean_checkout(&repo.source, checkout, &inventory, policy, reused_ignored)?;

    for name in &inventory.directories {
        fs::create_dir_all(resolve(checkout, name)?)?;
    }

    for (name, revision) in &inventory.repositories {
        sync_nested(repo, checkout, name, revision)?;
    }

    let mut cleared = Vec::new();
    if !same_inputs {
        for name in policy.reset_on_change {
            let path = resolve(checkout, name)?;
            if filesystem::metadata(&path)?.is_some() {
                filesystem::remove(&path)?;
                cleared.push(name.clone());
            }
        }
    }

    let (copied, records) = copy::sync_files(&repo.source, checkout, &inventory.files, &manifest)?;

    let next = Manifest {
        index,
        commit: Some(commit.clone()),
        entries: records,
    };

    if next != manifest {
        filesystem::write_compressed_json(&manifest_path, &next)?;
    }

    let kept = policy
        .retain
        .iter()
        .filter(|path| !cleared.iter().any(|reset| overlaps(path, reset)))
        .filter_map(|p| kept_paths.remove(p))
        .collect();
    Ok(CheckoutSync {
        signature,
        same_inputs,
        copied,
        unchanged: inventory.files.len() - copied,
        kept,
        cleared,
        records: inventory.files,
        excluded: policy
            .retain
            .iter()
            .chain(policy.include_ignored)
            .cloned()
            .collect(),
        commit: commit.clone(),
    })
}

/// Locates the inventory Warm saves after mirroring inputs into a checkout.
pub(crate) fn manifest_path(repo: &Repo, checkout: &BuildCheckoutId) -> PathBuf {
    repo.state.join(checkout).with_extension("mirror.json.zst")
}

fn sync_nested(repo: &Repo, checkout: &Path, name: &Path, commit: &CommitId) -> Result<()> {
    let dest = resolve(checkout, name)?;
    let admin = dest.join(".git");
    let format = commit.object_format();

    if let Some(entry) = filesystem::metadata(&admin)? {
        ensure!(
            entry.is_dir(),
            "Unexpected Git metadata inside build checkout: {}",
            dest.display()
        );

        let actual = run(git(&dest)?.args(["rev-parse", "--absolute-git-dir"]))?;
        ensure!(
            Path::new(actual.trim_end_matches('\n')) == admin,
            "Unexpected Git metadata inside build checkout: {}",
            dest.display()
        );

        if run(git(&dest)?.args(["rev-parse", "--show-object-format"]))?.trim_end() != format {
            filesystem::remove(&admin)?;
        }
    }

    if filesystem::metadata(&admin)?.is_none() {
        run(git(&dest)?.args(["init", "--quiet", &format!("--object-format={format}")]))?;
    }

    if fs::read_to_string(admin.join("HEAD"))?.trim_end() != commit.as_str() {
        run(git(&dest)?
            .args(["fetch", "--quiet", "--no-tags", "--no-write-fetch-head"])
            .arg(resolve(&repo.source, name)?)
            .arg(commit.as_str()))?;
        run(git(&dest)?.args(["update-ref", "--no-deref", "HEAD", commit.as_str()]))?;
    }

    run(git(&dest)?.args(["reset", "--mixed", "--no-refresh", commit.as_str()]))?;
    Ok(())
}

#[cfg(test)]
mod tests;
