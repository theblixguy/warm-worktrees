use crate::repo::{CommitId, git, output, relative_path};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
};

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    #[serde(default)]
    verification_files: Vec<String>,
}

/// Selects the configuration, its symlink targets and the files named by the base commit or caller.
///
/// # Errors
///
/// Returns an error if a path is invalid or the base configuration cannot be read.
pub(super) fn verification_paths(
    root: &Path,
    hash: &CommitId,
    additional: &[String],
) -> Result<Vec<String>> {
    let mut paths = vec!["warm.json5".to_owned()];
    let settings = read_base_settings(root, hash, &mut paths)
        .with_context(|| format!("Reading warm.json5 at {hash}"))?;
    paths.extend(settings.verification_files);
    paths.extend_from_slice(additional);
    let mut selected = Vec::new();
    let mut seen = HashSet::new();
    for name in &paths {
        let path = relative_path(name)?;
        if seen.insert(path) {
            selected.push(path.to_owned());
        }
    }
    Ok(selected)
}

fn read_base_settings(
    root: &Path,
    hash: &CommitId,
    selected: &mut Vec<String>,
) -> Result<Settings> {
    let mut directory = PathBuf::new();
    let mut pending = VecDeque::from(["warm.json5".to_owned()]);
    let mut links = 0;
    while let Some(name) = pending.pop_front() {
        match name.as_str() {
            "" | "." => continue,
            ".." => {
                ensure!(
                    directory.pop(),
                    "The configuration link points outside the repository"
                );
                continue;
            }
            _ => (),
        }
        let path = directory.join(&name);
        let path = relative_path(path.to_str().context("Invalid configuration path")?)?;
        let record = output(git(root)?.args(["ls-tree", "-z", hash.as_str(), "--", path]))?;
        if record.is_empty() && links == 0 {
            return Ok(Settings::default());
        }
        let mode = record
            .split(|&b| b == b' ')
            .next()
            .filter(|mode| !mode.is_empty())
            .with_context(|| format!("Missing configuration path {path}"))?;
        match mode {
            b"040000" => directory.push(name),
            b"100644" | b"100755" if pending.is_empty() => {
                let raw = output(git(root)?.args(["show", &format!("{hash}:{path}")]))?;
                if links != 0 {
                    selected.push(path.to_owned());
                }
                return Ok(json5::from_str(std::str::from_utf8(&raw)?)?);
            }
            b"120000" => {
                links += 1;
                ensure!(links <= 40, "Too many configuration symlinks at {path}");
                selected.push(path.to_owned());
                let raw = output(git(root)?.args(["show", &format!("{hash}:{path}")]))?;
                let target = std::str::from_utf8(&raw)?;
                ensure!(
                    !target.starts_with('/'),
                    "Configuration link at {path} must be relative to the repository"
                );
                for component in target.split('/').rev() {
                    pending.push_front(component.to_owned());
                }
            }
            _ => bail!("Expected a configuration file at {path}"),
        }
    }
    bail!("The configuration link points to a directory")
}
