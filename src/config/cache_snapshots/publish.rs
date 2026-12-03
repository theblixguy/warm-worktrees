use super::{
    CacheGroup, CacheInventory, Publication, SnapshotEntry, SnapshotId, SnapshotManifest,
    check_directory, inventory, latest_publisher, lock_manifest, publisher_directory,
    remove_obsolete_copies, validated_manifest, warn, writer_lock_path,
};
use crate::config::paths::{self, checked, metadata, write_json};
use crate::config::{Config, Plan};
use crate::filesystem::file_lock::{self, Access};
use crate::filesystem::remove_private_tree;
use crate::pool::BuildCheckoutId;
use crate::repo::Repo;
use anyhow::{Result, ensure};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

struct Candidate {
    source: PathBuf,
    inventory: CacheInventory,
    entry: SnapshotEntry,
    changed: bool,
}

#[derive(Default)]
struct Staged {
    objects: Vec<PathBuf>,
}

impl Config {
    /// Publishes the configured cache paths from the source worktree for reuse by other checkouts.
    ///
    /// # Errors
    ///
    /// Returns an error if the paths are missing from the configuration, overlap tracked files or
    /// cannot be published.
    pub(crate) fn save_caches(&self, repo: &Repo) -> Result<()> {
        ensure!(
            !self.copy_to_new_checkouts.is_empty(),
            "List the caches to save under copyToNewCheckouts in warm.json5"
        );

        repo.require_cloning_to(&repo.state)?;
        let tracked = paths::source_paths(&repo.source, paths::SourceKind::Tracked)?;
        ensure!(
            !self
                .copy_to_new_checkouts
                .iter()
                .any(|p| tracked.iter().any(|f| paths::overlaps(f, p))),
            "Cannot save tracked files as a build cache"
        );
        ensure!(
            CacheGroup::explicit(&self.copy_to_new_checkouts).publish(repo, &repo.source, None)?,
            "None of the configured caches exist in {}",
            repo.source.display()
        );

        Ok(())
    }
}

impl Plan<'_> {
    /// Publishes reusable caches from the leased build checkout for later builds.
    ///
    /// # Errors
    ///
    /// Propagates failures that prevent cloning. Unavailable optional caches can be skipped.
    pub(crate) fn save_build_caches(&self, repo: &Repo, lease: &crate::pool::Lease) -> Result<()> {
        for group in [&self.explicit, &self.inferred, &self.typecheck_cache] {
            if let Err(error) = group.publish(repo, &lease.path, Some(&lease.id)) {
                super::skip_unavailable_cache(error)?;
            }
        }
        Ok(())
    }
}

impl CacheGroup {
    /// Publishes the available caches and returns whether it committed a manifest.
    ///
    /// # Errors
    ///
    /// Returns an error if the store cannot be locked or a required snapshot cannot be verified or
    /// published.
    pub(in crate::config) fn publish(
        &self,
        repo: &Repo,
        source: &Path,
        owner: Option<&BuildCheckoutId>,
    ) -> Result<bool> {
        if self.paths.is_empty() {
            return Ok(false);
        }

        let _writer = file_lock::acquire(
            &writer_lock_path(repo),
            if owner.is_some() {
                Access::Shared
            } else {
                Access::Exclusive
            },
        )?;

        let store = self.store(repo)?;
        let dir = publisher_directory(&store, owner)?;

        if owner.is_some() && metadata(&dir.join("retired"))?.is_some() {
            let _reader = lock_manifest(repo, Access::Exclusive)?;
            paths::remove(&dir.join("retired"))?;
        }

        fs::create_dir_all(&dir)?;
        let last = validated_manifest(&dir.join("current.json"))?;
        let previous = last.as_ref().map_or_default(|m| {
            m.entries
                .iter()
                .map(|e| (&e.name, e))
                .collect::<BTreeMap<_, _>>()
        });

        let mut staged = Staged::default();
        let mut entries = Vec::new();
        let mut snapshots = Vec::new();

        for (name, publication) in self.candidates(source) {
            let previous = previous.get(&name).copied();
            let staged_entry = stage_entry(source, &dir, name, previous, &mut staged);
            let candidate = match staged_entry {
                Ok(Some(candidate)) => candidate,
                Ok(None) => continue,
                Err(error) if publication == Publication::Independent => {
                    super::skip_unavailable_cache(error)?;
                    continue;
                }
                Err(error) => return Err(error),
            };

            if publication == Publication::Independent
                && candidate.changed
                && let Err(error) = candidate.verify_source_unchanged()
            {
                warn(&error);
                continue;
            }

            snapshots.push((candidate, publication));
        }

        if snapshots.is_empty() && owner.is_none() {
            return Ok(false);
        }

        for (candidate, publication) in &snapshots {
            if *publication == Publication::Together && (candidate.changed || snapshots.len() > 1) {
                candidate.verify_source_unchanged()?;
            }

            if candidate.changed {
                candidate.inventory.save(&dir.join(&candidate.entry.id))?;
            }

            entries.push(candidate.entry.clone());
        }

        let mut names = self.paths.clone();
        names.sort();

        let manifest = SnapshotManifest {
            names,
            compatibility: self.scope.compatibility().map(str::to_owned),
            entries,
        };

        let guard = lock_manifest(repo, Access::Exclusive)?;
        commit_manifest(&store, &dir, owner, &manifest, &mut staged)?;
        drop(guard);
        for (snapshot, _) in snapshots {
            if snapshot.changed
                && let Some(spare) = snapshot.entry.spare
            {
                snapshot.inventory.trim(&dir.join(spare))?;
            }
        }

        remove_obsolete_copies(&dir, &manifest.entries)?;
        Ok(true)
    }
}

impl Candidate {
    fn verify_source_unchanged(&self) -> Result<()> {
        inventory::verify_unchanged(&self.source, &self.inventory.fingerprint)
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        for object in &self.objects {
            let _ = remove_private_tree(object);
        }
    }
}

fn stage_entry(
    source: &Path,
    dir: &Path,
    name: PathBuf,
    previous: Option<&SnapshotEntry>,
    staged: &mut Staged,
) -> Result<Option<Candidate>> {
    let source = checked(source, &name)?;
    let Some(metadata) = metadata(&source)? else {
        return Ok(None);
    };

    let inventory = CacheInventory::read(&source)?;
    if let Some(previous) = previous
        && previous.fingerprint == inventory.fingerprint
        && checked(dir, &previous.id.as_ref().join("data"))?.exists()
    {
        return Ok(Some(Candidate {
            source,
            inventory,
            entry: previous.clone(),
            changed: false,
        }));
    }

    let id = previous
        .and_then(|entry| entry.spare.clone())
        .unwrap_or_else(SnapshotId::new);
    let object = checked(dir, id.as_ref())?;
    check_directory(&object)?;
    fs::create_dir_all(&object)?;
    staged.objects.push(object.clone());
    inventory.stage(&source, &object)?;

    let spare = previous
        .filter(|_| metadata.is_dir())
        .map(|entry| entry.id.clone());
    let entry = SnapshotEntry {
        name,
        id,
        fingerprint: inventory.fingerprint.clone(),
        spare,
    };
    Ok(Some(Candidate {
        source,
        inventory,
        entry,
        changed: true,
    }))
}

fn commit_manifest(
    store: &Path,
    dir: &Path,
    owner: Option<&BuildCheckoutId>,
    manifest: &SnapshotManifest,
    staged: &mut Staged,
) -> Result<()> {
    let old = latest_publisher(store)?;
    let old_dir = publisher_directory(store, old.as_ref())?;
    if old.is_none() && owner.is_some() {
        validated_manifest(&store.join("current.json"))?;
    }

    write_json(&dir.join("current.json"), manifest)?;
    staged.objects.clear();
    paths::remove(&dir.join("retired"))?;
    if old.as_ref() != owner {
        if let Some(owner) = owner {
            write_json(&store.join("latest.json"), &owner)?;
        } else {
            paths::remove(&store.join("latest.json"))?;
        }

        if old.is_some() && metadata(&old_dir.join("retired"))?.is_some() {
            remove_private_tree(&old_dir)?;
        } else if old.is_none() {
            paths::remove(&store.join("current.json"))?;
            remove_obsolete_copies(store, &[])?;
        }
    }

    Ok(())
}
