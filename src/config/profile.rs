use super::arguments::{
    Condition, LocationOption, arguments, filename, flag, option_value, validate_executable,
    variable, word,
};
use super::cache_snapshots::CacheScope;
use super::{Config, Plan, environment::CACHE_DIRECTORY_PLACEHOLDER, paths};
use crate::repo::{Repo, source_files::SourceFiles};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Build-tool settings for inferring cache paths and recognising diagnostic remarks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Profile {
    pub(super) executable: String,
    compiler: Option<Compiler>,
    when: Option<Condition>,
    caches: Option<Vec<Cache>>,
    pub(super) checkout_inputs: Option<Vec<PathBuf>>,
    pub(super) remarks: Option<Remarks>,
}

/// Selects the compiler whose configuration Warm can inspect for incremental build paths.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Compiler {
    TypeScript,
}

/// The diagnostic markers a build tool prints for cache hits and misses.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Remarks {
    pub(crate) hit: String,
    pub(crate) miss: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Cache {
    directory: Option<PathBuf>,
    from: Option<Vec<Source>>,
    manifest: Option<Manifest>,
    add_option: Option<String>,
    ignore_contains: Option<String>,
    copy_to_new_checkouts: Option<CacheCopy>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged, deny_unknown_fields)]
enum Source {
    Option { option: String },
    Env { env: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Manifest {
    name: String,
    location_option: Option<LocationOption>,
    location_kind: Option<Location>,
    search: Option<Search>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Location {
    File,
    Directory,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Search {
    Nearest,
    All,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged, deny_unknown_fields)]
enum CacheCopy {
    Enabled(bool),
    Entries(Entries),
    Paths(Vec<PathBuf>),
    Except {
        #[serde(rename = "entriesExcept")]
        entries_except: Vec<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Entries {
    Entries,
}

impl Profile {
    /// Normalises the profile's paths and validates its executable, conditions and cache settings.
    ///
    /// # Errors
    ///
    /// Returns an error for a malformed profile or incompatible settings.
    pub(super) fn validate(&mut self) -> Result<()> {
        validate_executable(&self.executable)?;
        if let Some(when) = &self.when {
            when.filter().validate()?;
        }

        if let Some(inputs) = &mut self.checkout_inputs {
            for p in inputs {
                *p = paths::normalize(p)?;
            }
        }

        if let Some(r) = &self.remarks {
            ensure!(
                word(&r.hit) && word(&r.miss) && r.hit != r.miss,
                "Cache hit and miss remarks must differ"
            );
        }

        let mut injected = BTreeSet::new();
        for c in self.caches.iter_mut().flatten() {
            ensure!(
                c.directory.is_some() || c.from.is_some(),
                "A cache needs a directory or a path source"
            );

            if let Some(dir) = &mut c.directory {
                *dir = paths::normalize(dir)?;
            }

            if let Some(from) = &c.from {
                ensure!(
                    !from.is_empty()
                        && from.iter().all(|s| match s {
                            Source::Option { option } => flag(option),
                            Source::Env { env } => variable(env),
                        }),
                    "Invalid cache path source"
                );
            }

            if let Some(m) = &c.manifest {
                ensure!(
                    c.directory.is_some()
                        && filename(&m.name)
                        && m.location_option
                            .as_ref()
                            .is_none_or(LocationOption::is_valid)
                        && (m.location_kind.is_none() || m.location_option.is_some()),
                    "Invalid cache manifest"
                );
            }

            if let Some(opt) = &c.add_option {
                ensure!(
                    flag(opt) && c.directory.is_some() && c.manifest.is_none(),
                    "addOption needs a working-directory-relative default directory"
                );
                ensure!(
                    injected.insert(opt),
                    "Each default option can occur only once per executable"
                );
            }

            if let Some(s) = &c.ignore_contains {
                ensure!(word(s), "Expected text in ignoreContains");
            }

            if let Some(
                CacheCopy::Paths(paths)
                | CacheCopy::Except {
                    entries_except: paths,
                },
            ) = &mut c.copy_to_new_checkouts
            {
                ensure!(
                    !paths.is_empty(),
                    "Expected at least one cache path in copyToNewCheckouts"
                );
                for p in paths {
                    *p = paths::normalize(p)?;
                }
            }
        }

        Ok(())
    }

    /// Checks whether the build arguments satisfy the profile's optional invocation condition.
    pub(super) fn matches(&self, cmd: &[String]) -> bool {
        self.when.as_ref().is_none_or(|w| w.filter().matches(cmd))
    }

    /// Adds the selected profile's compiler and cache settings to the build plan.
    ///
    /// # Errors
    ///
    /// Returns an error if Warm cannot inspect the source files or resolve the profile's settings.
    pub(super) fn apply(
        &self,
        repo: &Repo,
        plan: &mut Plan<'_>,
        source: &mut SourceFiles<'_>,
    ) -> Result<()> {
        let config = plan.config;
        plan.compiler = self.compiler;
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

        let reserved = self
            .retain
            .iter()
            .chain(&self.include_ignored)
            .chain(&self.reset_on_revision_change);

        if reserved
            .chain(source_files)
            .any(|path| paths::overlaps(relative, path))
            || self.outputs.iter().any(|path| relative.starts_with(path))
        {
            return Ok(false);
        }

        let Ok(path) = paths::checked(&repo.source, relative) else {
            return Ok(false);
        };

        if paths::metadata(&path)?.is_some_and(|entry| !entry.is_dir()) {
            return Ok(false);
        }

        plan.retain.push(relative.to_owned());
        if let Some(copy) = copy {
            copy.select(relative, &mut plan.inferred);
        }

        Ok(true)
    }
}

impl CacheCopy {
    fn select(&self, root: &Path, group: &mut super::cache_snapshots::CacheGroup) {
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

/// Finds a profile by executable name, trying the supplied names in order.
pub(super) fn applicable<'a>(profiles: &'a [Profile], names: &[String]) -> Option<&'a Profile> {
    names
        .iter()
        .find_map(|name| profiles.iter().find(|p| &p.executable == name))
}
