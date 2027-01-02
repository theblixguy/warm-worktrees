use super::{Cache, CacheCopy, Location, Manifest, Profile, Search, Source};
use crate::build::history::SkippedCache;
use crate::config::arguments::{arguments, option_value};
use crate::config::cache_snapshots::{CacheGroup, CacheScope};
use crate::config::{Config, Plan, environment::CACHE_DIRECTORY_PLACEHOLDER, paths};
use crate::repo::{Repo, source_files::SourceFiles};
use anyhow::Result;
use std::path::{Path, PathBuf};

impl Profile {
    /// Adds the selected profile's compiler and cache settings to the build plan.
    ///
    /// # Errors
    ///
    /// Returns an error if Warm cannot inspect the source files or resolve the profile's settings.
    pub(in crate::config) fn apply(
        &self,
        repo: &Repo,
        plan: &mut Plan<'_>,
        source: &mut SourceFiles<'_>,
    ) -> Result<()> {
        let config = plan.config;
        plan.compiler = self
            .compiler
            .as_deref()
            .and_then(|name| repo.profiles.compiler(name));
        let Some(caches) = &self.caches else {
            return Ok(());
        };

        let source_files = source.protected_paths()?;
        plan.inferred.scope = CacheScope::Tool {
            name: self.executable.clone(),
            compatibility: None,
        };
        plan.inferred.excluded.clone_from(&config.outputs);

        let mut prepend = Vec::new();
        for cache in caches {
            let (candidates, default_option) =
                cache.directories(repo, config, arguments(&plan.command));
            for directory in candidates {
                if let Ok(relative) = directory.strip_prefix(&repo.source)
                    && config.retain_cache(
                        repo,
                        plan,
                        relative,
                        &source_files,
                        cache.copy_to_new_checkouts.as_ref(),
                    )?
                    && let Some((flag, value)) = default_option
                {
                    prepend.extend([flag.to_owned(), value.to_string_lossy().into_owned()]);
                }
            }
        }

        plan.command.splice(1..1, prepend);
        paths::stable_unique(&mut plan.retain);
        plan.inferred.paths.retain(|p| {
            plan.inferred.entries.contains(p)
                || !config.outputs.iter().any(|o| paths::overlaps(o, p))
        });
        plan.inferred.paths = paths::outermost(&plan.inferred.paths);

        Ok(())
    }
}

impl Cache {
    fn directories<'a>(
        &'a self,
        repo: &Repo,
        config: &Config,
        args: &[String],
    ) -> (Vec<PathBuf>, Option<(&'a str, &'a Path)>) {
        let supplied = self
            .add_option
            .as_deref()
            .and_then(|flag| option_value(args, flag));
        let configured = supplied.map(str::to_owned).or_else(|| {
            self.from.iter().flatten().find_map(|source| match source {
                Source::Option { option } => option_value(args, option).map(str::to_owned),
                Source::Env { env } => config
                    .env
                    .get(env)
                    .cloned()
                    .or_else(|| std::env::var(env).ok()),
            })
        });

        if let Some(value) = configured.filter(|value| !value.is_empty()) {
            let usable = !Path::new(&value).is_absolute()
                && !value.contains(CACHE_DIRECTORY_PLACEHOLDER)
                && self
                    .ignore_contains
                    .as_ref()
                    .is_none_or(|text| !value.contains(text));
            return (
                usable
                    .then(|| paths::joined(&repo.cwd, Path::new(&value)))
                    .into_iter()
                    .collect(),
                None,
            );
        }

        let Some(directory) = self.directory.as_deref().filter(|_| supplied.is_none()) else {
            return (Vec::new(), None);
        };

        if let Some(manifest) = &self.manifest {
            let roots = manifest
                .roots(repo, args)
                .into_iter()
                .map(|root| root.join(directory))
                .collect();
            return (roots, None);
        }

        (
            vec![repo.cwd.join(directory)],
            self.add_option.as_deref().map(|flag| (flag, directory)),
        )
    }
}

impl Manifest {
    fn roots(&self, repo: &Repo, args: &[String]) -> Vec<PathBuf> {
        let location = self
            .location_option
            .as_ref()
            .and_then(|option| option.value_in(args))
            .unwrap_or("");
        if Path::new(location).is_absolute() {
            return Vec::new();
        }

        let start = paths::joined(&repo.cwd, Path::new(location));
        let start = if !location.is_empty() && self.location_kind == Some(Location::File) {
            start.parent().unwrap_or(&start)
        } else {
            &start
        };
        let mut matches = start
            .ancestors()
            .take_while(|path| path.starts_with(&repo.source))
            .filter(|path| {
                std::fs::symlink_metadata(path.join(&self.name)).is_ok_and(|entry| entry.is_file())
            })
            .map(Path::to_owned);

        if self.search == Some(Search::All) {
            matches.collect()
        } else {
            matches.next().into_iter().collect()
        }
    }
}

impl Config {
    fn retain_cache(
        &self,
        repo: &Repo,
        plan: &mut Plan<'_>,
        relative: &Path,
        source_files: &[PathBuf],
        copy: Option<&CacheCopy>,
    ) -> Result<bool> {
        if paths::normalize(relative).is_err() {
            return Ok(false);
        }
        if self.retain.iter().any(|path| relative.starts_with(path)) {
            return Ok(true);
        }

        if let Some(reason) = self.cache_conflict(repo, relative, source_files)? {
            plan.skipped_caches.push(SkippedCache {
                path: relative.to_owned(),
                reason,
            });
            return Ok(false);
        }

        plan.retain.push(relative.to_owned());
        if let Some(copy) = copy {
            copy.select(relative, &mut plan.inferred);
        }

        Ok(true)
    }

    fn cache_conflict(
        &self,
        repo: &Repo,
        relative: &Path,
        source_files: &[PathBuf],
    ) -> Result<Option<String>> {
        let mut reserved = self
            .retain
            .iter()
            .chain(&self.include_ignored)
            .chain(&self.reset_on_revision_change);

        if let Some(path) = reserved.find(|path| paths::overlaps(relative, path)) {
            return Ok(Some(format!("project settings cover {}", path.display())));
        }
        if let Some(path) = self.outputs.iter().find(|path| relative.starts_with(path)) {
            return Ok(Some(format!(
                "overlaps requested output {}",
                path.display()
            )));
        }
        if let Some(path) = source_files
            .iter()
            .find(|path| paths::overlaps(relative, path))
        {
            return Ok(Some(format!("overlaps source file {}", path.display())));
        }

        let path = match paths::checked(&repo.source, relative) {
            Ok(path) => path,
            Err(error) => return Ok(Some(error.to_string())),
        };

        if paths::metadata(&path)?.is_some_and(|entry| !entry.is_dir()) {
            return Ok(Some("expected a directory".into()));
        }
        Ok(None)
    }
}

impl CacheCopy {
    fn select(&self, root: &Path, group: &mut CacheGroup) {
        match self {
            Self::Enabled(false) => (),
            Self::Enabled(true) => group.paths.push(root.to_owned()),
            Self::Paths(children) => group
                .paths
                .extend(children.iter().map(|path| root.join(path))),
            Self::Entries(_) | Self::Except { .. } => {
                group.paths.push(root.to_owned());
                group.entries.push(root.to_owned());
                if let Self::Except { entries_except } = self {
                    group
                        .omit
                        .extend(entries_except.iter().map(|path| root.join(path)));
                }
            }
        }
    }
}
