use std::fs::{self, File};
use std::path::PathBuf;
use std::time::Instant;

use anyhow::Result;

use super::{
    check_directory, latest_publisher, publisher_directory, remove_obsolete_copies, snapshot_root,
    validated_manifest, writer_lock_path,
};
use crate::config::paths::{metadata, write_json};
use crate::filesystem::file_lock::{self, Access};
use crate::filesystem::remove_private_tree;
use crate::mirror::files::is_sha256_digest;
use crate::pool::BuildCheckoutId;
use crate::repo::Repo;

/// Waits for cache writers and holds their lock while a checkout and its archived cache are retired.
#[derive(Debug)]
pub(crate) struct SnapshotRetirement {
    root: PathBuf,
    _writer: File,
}

impl SnapshotRetirement {
    /// Locks an existing cache snapshot store before the caller removes the checkout.
    ///
    /// Returns `None` if the repository has no cache snapshot store. Without a deadline,
    /// the call waits for any active publishers to finish.
    ///
    /// # Errors
    ///
    /// Returns an error if the store cannot be inspected or the lock cannot be acquired
    /// within the available time.
    pub(crate) fn for_checkout_removal(
        repo: &Repo,
        deadline: Option<Instant>,
    ) -> Result<Option<Self>> {
        if !snapshot_root(repo).try_exists()? {
            return Ok(None);
        }
        Self::lock(repo, deadline).map(Some)
    }

    fn lock(repo: &Repo, deadline: Option<Instant>) -> Result<Self> {
        let path = writer_lock_path(repo);
        let writer = match deadline {
            Some(deadline) => file_lock::acquire_until(&path, deadline)?,
            None => file_lock::acquire(&path, Access::Exclusive)?,
        };
        Ok(Self {
            root: snapshot_root(repo),
            _writer: writer,
        })
    }

    /// Keeps the latest published cache available until another checkout replaces it.
    ///
    /// Older archives owned by this checkout are removed before the lock is released.
    ///
    /// # Errors
    ///
    /// Returns an error if an archive is invalid or cannot be updated or removed.
    pub(crate) fn retire(self, id: &BuildCheckoutId) -> Result<()> {
        let root = self.root;
        check_directory(&root)?;
        if metadata(&root)?.is_none() {
            return Ok(());
        }

        let profiles = fs::read_dir(&root)?;
        let mut stores = vec![root];
        for entry in profiles {
            let entry = entry?;
            if entry.file_name().to_str().is_some_and(is_sha256_digest)
                && entry.file_type()?.is_dir()
            {
                stores.push(entry.path());
            }
        }

        for store in stores {
            let dir = publisher_directory(&store, Some(id))?;
            if metadata(&dir)?.is_none() {
                continue;
            }

            if latest_publisher(&store)?.as_ref() == Some(id) {
                if let Some(mut manifest) = validated_manifest(&dir.join("current.json"))? {
                    for entry in &mut manifest.entries {
                        entry.spare = None;
                    }
                    write_json(&dir.join("current.json"), &manifest)?;
                    remove_obsolete_copies(&dir, &manifest.entries)?;
                }

                write_json(&dir.join("retired"), &true)?;
            } else {
                remove_private_tree(&dir)?;
            }
        }

        Ok(())
    }
}

/// Retires a failed build's cached files once active cache writers have finished.
///
/// # Errors
///
/// Returns an error if the cache snapshot store cannot be locked or its archives cannot be retired.
pub(crate) fn discard_failed_snapshots(repo: &Repo, id: &BuildCheckoutId) -> Result<()> {
    SnapshotRetirement::lock(repo, None)?.retire(id)
}
