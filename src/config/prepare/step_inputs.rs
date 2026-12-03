use super::{Planned, checked, entries, metadata, paths};
use crate::config::hash_json;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

/// The step definition and input versions used to decide whether prepared outputs are reusable.
#[derive(Serialize, Deserialize)]
pub(super) struct StepInputs {
    definition: String,
    environment: Vec<(String, String)>,
    files: Vec<(PathBuf, Option<InputVersion>)>,
}

#[derive(PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum InputVersion {
    Absent,
    Directory,
    #[serde(untagged)]
    Fingerprint(String),
}

impl Planned<'_> {
    /// Records the definition, environment and matching file inputs visible to this step.
    ///
    /// # Errors
    ///
    /// Returns an error if Warm cannot resolve, read or fingerprint an input.
    pub(super) fn capture_inputs(
        &self,
        checkout: &Path,
        inputs: &BTreeSet<PathBuf>,
        env: &BTreeMap<String, String>,
    ) -> Result<StepInputs> {
        let mut files = BTreeMap::new();
        for pat in &self.patterns {
            let mut matched = false;
            for p in inputs.iter().filter(|p| pat.matches(p)) {
                if pat.matcher.is_some()
                    && metadata(&checked(checkout, p)?)?.is_some_and(|m| m.is_dir())
                {
                    continue;
                }

                files.insert(p.clone(), input_version(checkout, p)?);
                matched = true;
            }

            for output in self.dependencies.keys() {
                entries(checkout, output, &mut |p, m| {
                    if pat.matches(p) && (pat.matcher.is_none() || !m.is_dir()) {
                        files.insert(p.to_owned(), input_version(checkout, p)?);
                        matched = true;
                    }
                    Ok(())
                })?;
            }

            if !matched {
                files.insert(pat.name.clone(), input_version(checkout, &pat.name)?);
            }
        }

        let environment = self
            .step
            .env_inputs
            .iter()
            .map(|k| {
                let v = env.get(k).cloned().or_else(|| std::env::var(k).ok());
                Ok((k.clone(), hash_json(&v)?))
            })
            .collect::<Result<_>>()?;
        Ok(StepInputs {
            definition: hash_json(self.step)?,
            environment,
            files: files.into_iter().collect(),
        })
    }
}

/// Describes the first reason a step's saved inputs cannot be reused, or returns `None` if they
/// match.
pub(super) fn input_change(previous: Option<&StepInputs>, current: &StepInputs) -> Option<String> {
    let Some(last) = previous else {
        return Some("No saved inputs for this step".into());
    };

    if last.definition != current.definition {
        return Some("Step definition changed".into());
    }

    if let Some(v) = changed(&last.environment, &current.environment) {
        return Some(format!("Environment changed: {v}"));
    }

    if let Some((p, _)) = current.files.iter().find(|(_, v)| v.is_none()) {
        return Some(format!("Cannot verify symlink target for {}", p.display()));
    }

    changed(&last.files, &current.files).map(|p| format!("Input changed: {}", p.display()))
}

fn changed<'a, K: Ord, V: PartialEq>(before: &'a [(K, V)], after: &'a [(K, V)]) -> Option<&'a K> {
    let mut old: BTreeMap<_, _> = before.iter().map(|(k, v)| (k, v)).collect();
    for (k, v) in after {
        if old.remove(k) != Some(v) {
            return Some(k);
        }
    }

    old.into_keys().next()
}

fn input_version(root: &Path, name: &Path) -> Result<Option<InputVersion>> {
    let path = checked(root, name)?;
    let Some(m) = metadata(&path)? else {
        return Ok(Some(InputVersion::Absent));
    };

    if m.is_symlink() {
        let Ok(target) = path.canonicalize() else {
            return Ok(None);
        };

        if !target.starts_with(root) || !target.is_file() {
            return Ok(None);
        }

        let fingerprint = hash_json(&(fs::read_link(path)?, paths::file_version(&target)?))?;
        return Ok(Some(InputVersion::Fingerprint(fingerprint)));
    }

    if m.is_dir() {
        return Ok(Some(InputVersion::Directory));
    }

    let fingerprint = paths::file_version(&path)?.to_string();
    Ok(Some(InputVersion::Fingerprint(fingerprint)))
}
