use crate::config::{Config, Plan};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

use super::{
    CacheGroup, CacheScope, inventory, latest_publisher, lock_manifest, publisher_directory,
    validated_manifest, warn,
};
use crate::config::paths::{self, checked, metadata};
use crate::filesystem::cloning::clone_tree;
use crate::filesystem::file_lock::Access;
use crate::mirror::files::{ensure_outputs_untracked, rename_exclusive};
use crate::repo::Repo;

impl Config {
    /// Restores missing caches that both the source and editing checkout declare.
    ///
    /// # Errors
    ///
    /// Returns an error if the settings cannot be read or the requested restore fails.
    pub(crate) fn restore_editing(&self, repo: &Repo, checkout: &Path) -> Result<Vec<PathBuf>> {
        if self.copy_to_new_checkouts.is_empty() {
            return Ok(Vec::new());
        }

        let accepted = Self::load_path(repo.profiles, checkout)?
            .copy_to_new_checkouts
            .into_iter()
            .filter(|path| self.copy_to_new_checkouts.contains(path))
            .collect::<Vec<_>>();
        CacheGroup::explicit(&accepted).restore(repo, checkout)
    }
}

impl Plan<'_> {
    /// Returns the profile-selected cache paths restored into this checkout.
    ///
    /// # Errors
    ///
    /// Returns an error if Warm cannot lock the cache snapshot store or the filesystem cannot clone the
    /// caches.
    pub(crate) fn restore_inferred(&self, repo: &Repo, checkout: &Path) -> Result<Vec<PathBuf>> {
        self.inferred.restore(repo, checkout)
    }

    /// Restores missing cache paths explicitly requested by the project and returns the paths
    /// installed.
    ///
    /// # Errors
    ///
    /// Returns an error if a requested path overlaps tracked files or the store cannot supply a
    /// clone on this filesystem.
    pub(crate) fn restore_explicit(&self, repo: &Repo, checkout: &Path) -> Result<Vec<PathBuf>> {
        self.explicit.restore(repo, checkout)
    }
}

impl CacheGroup {
    /// Copies available caches at vacant destinations and returns the paths it installed.
    ///
    /// # Errors
    ///
    /// Returns an error for an unsafe explicit destination, a lock failure or unsupported cloning.
    pub(in crate::config) fn restore(
        &self,
        repo: &Repo,
        destination: &Path,
    ) -> Result<Vec<PathBuf>> {
        let mut restored = Vec::new();
        if self.paths.is_empty() {
            return Ok(restored);
        }

        let check = ensure_outputs_untracked(&repo.source, &self.paths)
            .and_then(|()| ensure_outputs_untracked(destination, &self.paths));
        if let Err(e) = check {
            if matches!(self.scope, CacheScope::Tool { .. }) {
                warn(&e);
                return Ok(restored);
            }
            return Err(e);
        }

        let _reader = lock_manifest(repo, Access::Shared)?;
        let saved = match self
            .store(repo)
            .and_then(|store| self.published_entries(&store))
        {
            Ok(entries) => entries,
            Err(error) => {
                warn(&error);
                None
            }
        };
        let candidates: Vec<_> = if let Some(entries) = &saved {
            let mut names: Vec<_> = self
                .paths
                .iter()
                .filter(|p| !self.entries.contains(p))
                .cloned()
                .chain(entries.keys().cloned())
                .collect();
            paths::stable_unique(&mut names);
            names
        } else {
            self.candidates(&repo.source)
                .into_iter()
                .map(|(p, _)| p)
                .collect()
        };

        for name in candidates {
            let published = saved.as_ref().and_then(|entries| entries.get(&name));
            match self.restore_entry(
                &repo.source,
                destination,
                name,
                published.map(PathBuf::as_path),
            ) {
                Ok(Some(name)) => restored.push(name),
                Ok(None) => (),
                Err(error) => super::skip_unavailable_cache(error)?,
            }
        }

        Ok(restored)
    }

    fn restore_entry(
        &self,
        source: &Path,
        destination: &Path,
        name: PathBuf,
        published: Option<&Path>,
    ) -> Result<Option<PathBuf>> {
        let to = checked(destination, &name)?;
        if metadata(&to)?.is_some() {
            return Ok(None);
        }

        let live = checked(source, &name)?;
        let cache_source = match &self.scope {
            CacheScope::Tool { compatibility, .. }
                if published.is_some() || compatibility.is_some() =>
            {
                published
            }
            _ if metadata(&live)?.is_some() => Some(live.as_path()),
            _ => published,
        };

        let Some(cache_source) = cache_source else {
            return Ok(None);
        };

        let before_copy = inventory::fingerprint(cache_source)?;
        let parent = to.parent().context("Missing cache parent")?;
        fs::create_dir_all(parent)?;

        let stage = tempfile::TempDir::with_prefix_in(".warm-cache-", parent)?;
        let data = stage.path().join("cache");
        clone_tree(cache_source, &data)?;
        inventory::verify_unchanged(cache_source, &before_copy)?;

        rename_exclusive(&data, &to)?;
        Ok(Some(name))
    }

    fn published_entries(&self, store: &Path) -> Result<Option<BTreeMap<PathBuf, PathBuf>>> {
        let dir = publisher_directory(store, latest_publisher(store)?.as_ref())?;
        let Some(manifest) = validated_manifest(&dir.join("current.json"))? else {
            return Ok(None);
        };

        let mut names = self.paths.clone();
        names.sort();
        if manifest.names != names
            || manifest.compatibility.as_deref() != self.scope.compatibility()
        {
            return Ok(None);
        }

        let mut entries = BTreeMap::new();
        for item in manifest.entries {
            let name = item.name;
            if self
                .excluded
                .iter()
                .chain(&self.omit)
                .any(|o| paths::overlaps(&name, o))
            {
                continue;
            }

            if !self.paths.iter().any(|p| {
                if self.entries.contains(p) {
                    name != *p && name.starts_with(p)
                } else {
                    p == &name
                }
            }) {
                continue;
            }

            let data = checked(&dir, &item.id.as_ref().join("data"))?;
            if metadata(&data)?.is_some() {
                entries.insert(name, data);
            }
        }

        Ok(Some(entries))
    }
}
