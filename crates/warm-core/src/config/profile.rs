mod apply;

use super::arguments::{
    Condition, LocationOption, filename, flag, validate_executable, variable, word,
};
use super::paths;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;

/// Build-tool settings for inferring cache paths and recognising diagnostic remarks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Profile {
    pub(super) executable: String,
    pub(super) compiler: Option<String>,
    when: Option<Condition>,
    caches: Option<Vec<Cache>>,
    pub(super) checkout_inputs: Option<Vec<PathBuf>>,
    pub(super) remarks: Option<Remarks>,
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
}

/// Finds a profile by executable name, trying the supplied names in order.
pub(super) fn applicable<'a>(profiles: &'a [Profile], names: &[String]) -> Option<&'a Profile> {
    names
        .iter()
        .find_map(|name| profiles.iter().find(|p| &p.executable == name))
}
