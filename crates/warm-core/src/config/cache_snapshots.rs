//! Copies build caches into checkouts that have no cache at the requested path.
//!
//! A snapshot is a saved copy of a cache file or directory. Warm can restore a snapshot
//! from an earlier build or clone a cache directly from the source worktree.

pub(super) mod inventory;
mod publish;
mod restore;
mod retire;

pub(crate) use retire::{SnapshotRetirement, discard_failed_snapshots};

use super::paths::{self, checked, metadata, read_json};
use crate::filesystem;
use crate::filesystem::file_lock::{self, Access};
use crate::pool::BuildCheckoutId;
use crate::repo::Repo;
use anyhow::{Result, ensure};
use inventory::CacheInventory;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Cache paths with the same rules for saving and restoring copies.
#[derive(Debug, Default)]
pub(super) struct CacheGroup {
    pub(super) scope: CacheScope,
    pub(super) paths: Vec<PathBuf>,
    pub(super) entries: Vec<PathBuf>,
    pub(super) omit: Vec<PathBuf>,
    pub(super) excluded: Vec<PathBuf>,
}

/// Selects the project-wide store or the named store for a tool's inferred cache.
#[derive(Debug, Default)]
pub(super) enum CacheScope {
    #[default]
    Project,
    Tool {
        name: String,
        compatibility: Option<String>,
    },
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Publication {
    Together,
    Independent,
}

#[derive(Serialize, Deserialize)]
struct SnapshotManifest {
    names: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compatibility: Option<String>,
    entries: Vec<SnapshotEntry>,
}

#[derive(Clone, Serialize, Deserialize)]
struct SnapshotEntry {
    name: PathBuf,
    id: SnapshotId,
    fingerprint: String,
    /// Previous copy of this directory, available for the next incremental update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spare: Option<SnapshotId>,
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "String")]
struct SnapshotId(String);

impl CacheScope {
    fn compatibility(&self) -> Option<&str> {
        match self {
            Self::Project => None,
            Self::Tool { compatibility, .. } => compatibility.as_deref(),
        }
    }
}

impl SnapshotId {
    fn new() -> Self {
        Self(Uuid::new_v4().to_string())
    }
}

impl TryFrom<String> for SnapshotId {
    type Error = &'static str;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        if name.len() == 36 && Uuid::parse_str(&name).is_ok() {
            Ok(Self(name))
        } else {
            Err("invalid cache snapshot ID")
        }
    }
}

impl AsRef<Path> for SnapshotId {
    fn as_ref(&self) -> &Path {
        Path::new(&self.0)
    }
}

impl CacheGroup {
    /// Groups the cache paths a project lists under `copyToNewCheckouts` in its configuration.
    pub(super) fn explicit(paths: &[PathBuf]) -> Self {
        Self {
            paths: paths.to_vec(),
            ..Self::default()
        }
    }

    fn store(&self, repo: &Repo) -> Result<PathBuf> {
        let root = snapshot_root(repo);
        check_directory(&root)?;
        let CacheScope::Tool { name, .. } = &self.scope else {
            return Ok(root);
        };

        let mut names = self.paths.clone();
        names.sort();

        let mut key = vec![serde_json::json!(name), serde_json::json!(names)];
        let mut entries = self.entries.clone();
        entries.sort();
        key.extend(entries.into_iter().map(|p| serde_json::json!(p)));
        if !self.omit.is_empty() {
            let mut omit = self.omit.clone();
            omit.sort();
            key.push(serde_json::json!(omit));
        }

        let path = root.join(super::hash_json(&key)?);
        check_directory(&path)?;

        Ok(path)
    }

    fn candidates(&self, root: &Path) -> Vec<(PathBuf, Publication)> {
        let mut names = Vec::new();
        for p in &self.paths {
            if self.entries.contains(p) {
                if let Err(e) = self.children(root, p, &mut names) {
                    warn(&e);
                }
            } else {
                names.push((p.clone(), Publication::Together));
            }
        }

        names
    }

    fn children(
        &self,
        root: &Path,
        p: &Path,
        names: &mut Vec<(PathBuf, Publication)>,
    ) -> Result<()> {
        let path = checked(root, p)?;
        if !metadata(&path)?.is_some_and(|m| m.is_dir()) {
            return Ok(());
        }

        let mut children: Vec<_> = fs::read_dir(&path)?.collect::<io::Result<_>>()?;
        children.sort_by_key(fs::DirEntry::file_name);
        for entry in children {
            let n = entry.file_name();
            if n.eq_ignore_ascii_case(".git") {
                continue;
            }

            let child = p.join(n);
            if self.excluded.iter().any(|v| paths::overlaps(v, &child))
                || self.omit.iter().any(|v| paths::within(&child, v))
            {
                continue;
            }

            if self.omit.iter().any(|v| paths::within(v, &child)) {
                self.children(root, &child, names)?;
            } else {
                names.push((child, Publication::Independent));
            }
        }

        Ok(())
    }
}

/// Returns the repository's cache snapshot directory if present and removes it in apply mode.
///
/// # Errors
///
/// Returns an error if the store cannot be locked, verified or removed.
pub(crate) fn prune_cache_snapshots(
    repo: &Repo,
    mode: crate::pool::Removal,
) -> Result<Option<PathBuf>> {
    let _writer = file_lock::acquire(&writer_lock_path(repo), Access::Exclusive)?;
    let _reader = lock_manifest(repo, Access::Exclusive)?;
    let path = snapshot_root(repo);
    check_directory(&path)?;
    if metadata(&path)?.is_none() {
        return Ok(None);
    }

    if mode == crate::pool::Removal::Apply {
        filesystem::remove_private_tree(&path)?;
    }

    Ok(Some(path))
}

fn snapshot_root(repo: &Repo) -> PathBuf {
    repo.state.join("cache-snapshots")
}

fn lock_manifest(repo: &Repo, access: Access) -> Result<File> {
    file_lock::acquire(&repo.state.join("cache-manifest.lock"), access)
}

fn writer_lock_path(repo: &Repo) -> PathBuf {
    repo.state.join("cache-writer.lock")
}

fn publisher_directory(store: &Path, owner: Option<&BuildCheckoutId>) -> Result<PathBuf> {
    if let Some(owner) = owner {
        let path = store.join(owner);
        check_directory(&path)?;

        Ok(path)
    } else {
        Ok(store.to_owned())
    }
}

fn check_directory(path: &Path) -> Result<()> {
    ensure!(
        metadata(path)?.is_none_or(|m| m.is_dir()),
        "Expected a cache snapshot directory at {}",
        path.display()
    );
    Ok(())
}

fn latest_publisher(store: &Path) -> Result<Option<BuildCheckoutId>> {
    read_json(&store.join("latest.json"))
}

fn validated_manifest(path: &Path) -> Result<Option<SnapshotManifest>> {
    let manifest: Option<SnapshotManifest> = read_json(path)?;
    if let Some(manifest) = &manifest {
        let mut ids = BTreeSet::new();
        for entry in &manifest.entries {
            paths::normalize(&entry.name)?;
            for id in std::iter::once(&entry.id).chain(&entry.spare) {
                ensure!(
                    ids.insert(id),
                    "{}: duplicate cache snapshot ID",
                    path.display()
                );
            }
        }
    }

    Ok(manifest)
}

fn remove_obsolete_copies(dir: &Path, keep: &[SnapshotEntry]) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let Some(id) = entry
            .file_name()
            .into_string()
            .ok()
            .and_then(|name| SnapshotId::try_from(name).ok())
        else {
            continue;
        };
        if !keep
            .iter()
            .any(|e| e.id == id || e.spare.as_ref() == Some(&id))
        {
            filesystem::remove_private_tree(&entry.path())?;
        }
    }

    Ok(())
}

fn skip_unavailable_cache(error: anyhow::Error) -> Result<()> {
    if error.is::<crate::filesystem::cloning::CloneUnsupported>() {
        return Err(error);
    }
    warn(&error);
    Ok(())
}

fn warn(e: &anyhow::Error) {
    eprintln!("warm: skipped cache snapshot: {e:#}");
}
