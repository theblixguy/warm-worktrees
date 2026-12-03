use std::collections::{BTreeMap, HashMap};
use std::fs::{self, FileTimes};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, ensure};

use super::cache::{FileRecord, Manifest};
use super::metadata::{Entry, FileKey, file_key};
use super::{PathVersion, version};
use crate::filesystem::{self, batch, cloning::clone_entry};
use crate::repo::path::resolve;

const CLONE_MIN_BATCH_SIZE: usize = 128;

struct Input<'a> {
    name: &'a Path,
    expected: &'a PathVersion,
}

/// A matching input can be ready for reuse even when its metadata cannot supply a file key.
enum CheckoutInput {
    Ready(Option<FileKey>),
    NeedsClone,
}

impl Input<'_> {
    fn inspect_checkout(
        &self,
        checkout: &Path,
        previous: Option<&FileRecord>,
    ) -> Result<CheckoutInput> {
        let Some(entry) = Entry::inspect(checkout, self.name)? else {
            return Ok(CheckoutInput::NeedsClone);
        };
        let key = entry.key();
        let unchanged = match previous {
            Some(record) if key.is_some() && record.checkout == key => {
                record.digest == *self.expected
            }
            _ => !entry.is_dir() && entry.input_version()? == *self.expected,
        };
        if unchanged {
            Ok(CheckoutInput::Ready(key))
        } else {
            Ok(CheckoutInput::NeedsClone)
        }
    }

    fn replace(&self, source: &Path, checkout: &Path) -> Result<Option<FileKey>> {
        let to = self.clear_destination(checkout)?;
        self.clone_to(source, &to)
    }

    fn clear_destination(&self, checkout: &Path) -> Result<PathBuf> {
        let to = resolve(checkout, self.name)?;
        filesystem::remove(&to)?;
        fs::create_dir_all(to.parent().context("Missing checkout parent")?)?;
        Ok(to)
    }

    fn record(&self, key: Option<FileKey>) -> (PathBuf, FileRecord) {
        (
            self.name.to_owned(),
            FileRecord {
                digest: self.expected.clone(),
                checkout: key,
            },
        )
    }

    fn clone_to(&self, source: &Path, destination: &Path) -> Result<Option<FileKey>> {
        clone_entry(&resolve(source, self.name)?, destination)?;
        if !matches!(self.expected, PathVersion::Symlink { .. }) {
            let now = SystemTime::now();
            fs::set_times_nofollow(
                destination,
                FileTimes::new().set_accessed(now).set_modified(now),
            )?;
        }
        ensure!(
            version(destination)? == *self.expected,
            "Input changed while copying: {}. Retry the build.",
            self.name.display()
        );
        file_key(destination)
    }
}

/// Installs the expected inputs and returns the number copied and the records for the next sync.
///
/// # Errors
///
/// Returns an error if an input changes during cloning or the checkout cannot be inspected or
/// updated.
pub(super) fn sync_files(
    source: &Path,
    checkout: &Path,
    files: &BTreeMap<PathBuf, PathVersion>,
    manifest: &Manifest,
) -> Result<(usize, Vec<(PathBuf, FileRecord)>)> {
    let inputs: Vec<_> = files
        .iter()
        .map(|(name, expected)| Input { name, expected })
        .collect();
    if manifest.entries.is_empty()
        && inputs.len() > batch::DEFAULT_MIN_BATCH_SIZE
        && let Some(records) = populate_empty_checkout(source, checkout, &inputs)?
    {
        return Ok((records.len(), records));
    }
    let previous: HashMap<_, _> = manifest
        .entries
        .iter()
        .map(|(n, r)| (n.as_path(), r))
        .collect();
    let mut inspected = batch::map(&inputs, |input| {
        input.inspect_checkout(checkout, previous.get(input.name).copied())
    })?;
    let copied = inspected
        .iter()
        .filter(|state| matches!(state, CheckoutInput::NeedsClone))
        .count();
    if copied >= 2 * batch::DEFAULT_MIN_BATCH_SIZE {
        clone_changed_inputs(source, checkout, &inputs, &mut inspected)?;
    }
    let mut records = Vec::with_capacity(inputs.len());
    for (input, state) in inputs.into_iter().zip(inspected) {
        let key = match state {
            CheckoutInput::Ready(key) => key,
            CheckoutInput::NeedsClone => input.replace(source, checkout)?,
        };
        records.push(input.record(key));
    }
    Ok((copied, records))
}

fn clone_changed_inputs(
    source: &Path,
    checkout: &Path,
    inputs: &[Input<'_>],
    inspected: &mut [CheckoutInput],
) -> Result<()> {
    let mut destinations = Vec::new();
    for (input, state) in inputs.iter().zip(inspected) {
        if matches!(state, CheckoutInput::NeedsClone) {
            destinations.push((input, input.clear_destination(checkout)?, state));
        }
    }
    match batch::map_with_min_batch_size(
        &destinations,
        CLONE_MIN_BATCH_SIZE,
        |(input, destination, _)| input.clone_to(source, destination),
    ) {
        Ok(cloned) => {
            for ((_, _, state), key) in destinations.into_iter().zip(cloned) {
                *state = CheckoutInput::Ready(key);
            }
            Ok(())
        }
        Err(error) if destination_exists(&error) => Ok(()),
        Err(error) => Err(error),
    }
}

fn destination_exists(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists)
}

fn populate_empty_checkout(
    source: &Path,
    checkout: &Path,
    inputs: &[Input<'_>],
) -> Result<Option<Vec<(PathBuf, FileRecord)>>> {
    let mut destinations = Vec::with_capacity(inputs.len());
    let mut parents = std::collections::HashSet::new();
    for input in inputs {
        let to = resolve(checkout, input.name)?;
        if filesystem::metadata(&to)?.is_some() {
            return Ok(None);
        }
        let parent = to.parent().context("Missing checkout parent")?;
        if parents.insert(parent.to_owned()) {
            fs::create_dir_all(parent)?;
        }
        destinations.push((input, to));
    }
    match batch::map_with_min_batch_size(&destinations, CLONE_MIN_BATCH_SIZE, |(input, to)| {
        Ok(input.record(input.clone_to(source, to)?))
    }) {
        Ok(records) => Ok(Some(records)),
        Err(error) if destination_exists(&error) => Ok(None),
        Err(error) => Err(error),
    }
}
