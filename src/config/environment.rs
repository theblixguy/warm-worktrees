use super::{Config, Plan};
use crate::repo::Repo;
use anyhow::Result;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

/// Placeholder for the shared cache directory in configured environment values.
pub(super) const CACHE_DIRECTORY_PLACEHOLDER: &str = "${WARM_CACHE_DIR}";

impl Config {
    /// Creates the shared cache directory and expands `${WARM_CACHE_DIR}` in the project's
    /// environment values.
    ///
    /// # Errors
    ///
    /// Returns an error if Warm cannot create the cache directory.
    pub(crate) fn environment(&self, repo: &Repo) -> Result<BTreeMap<String, String>> {
        let cache = repo.state.join("cache");
        fs::create_dir_all(&cache)?;

        let cache = cache.to_string_lossy();
        let mut env = self
            .env
            .iter()
            .map(|(name, value)| {
                (
                    name.clone(),
                    value.replace(CACHE_DIRECTORY_PLACEHOLDER, &cache),
                )
            })
            .collect::<BTreeMap<_, _>>();
        env.insert("WARM_CACHE_DIR".into(), cache.into_owned());

        Ok(env)
    }
}

impl Plan<'_> {
    /// Sets the build's `PWD` and redirects worktree-local search paths to the build checkout.
    ///
    /// # Errors
    ///
    /// Returns an error if the resulting search path cannot be encoded for the environment.
    pub(crate) fn checkout_environment(
        &self,
        repo: &Repo,
        checkout: &Path,
    ) -> Result<BTreeMap<String, String>> {
        let mut env = self.env.clone();
        let path = env
            .get("PATH")
            .cloned()
            .or_else(|| std::env::var("PATH").ok());

        if let Some(path) = path {
            let mut roots = vec![repo.source.as_path()];
            if let Some(sibling) = repo.invoking_worktree.as_deref() {
                roots.push(sibling);
            }

            roots.sort_by_key(|r| std::cmp::Reverse(r.components().count()));
            let mapped = std::env::split_paths(&path).map(|entry| {
                checkout_search_path(&entry, &roots)
                    .filter(|relative| {
                        relative
                            .iter()
                            .next()
                            .is_none_or(|name| !name.eq_ignore_ascii_case(".git"))
                    })
                    .map_or(entry, |relative| checkout.join(relative))
            });
            env.insert(
                "PATH".into(),
                std::env::join_paths(mapped)?.to_string_lossy().into_owned(),
            );
        }

        env.insert("PWD".into(), checkout.to_string_lossy().into_owned());
        Ok(env)
    }
}

fn checkout_search_path(entry: &Path, roots: &[&Path]) -> Option<PathBuf> {
    if !entry.is_absolute() {
        return None;
    }

    let relative_to_root = |path: &Path| {
        roots
            .iter()
            .find_map(|root| path.strip_prefix(root).ok().map(Path::to_owned))
    };

    let path = super::paths::joined(Path::new("/"), entry);
    if let Some(relative) = relative_to_root(&path) {
        return Some(relative);
    }

    let mut mapped = None;
    for ancestor in path.ancestors() {
        let Ok(canonical) = fs::canonicalize(ancestor) else {
            continue;
        };

        if let Some(relative) = relative_to_root(&canonical) {
            let at_root = relative.is_empty();
            mapped = Some(relative.join(path.strip_prefix(ancestor).ok()?));
            if at_root {
                break;
            }
        }

        if canonical == ancestor {
            break;
        }
    }

    mapped
}
