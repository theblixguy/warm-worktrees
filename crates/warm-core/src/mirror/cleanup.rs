use super::{MirrorPolicy, PathVersion, ignored, inventory::Inventory};
use crate::filesystem;
use crate::repo::{CommitId, path::overlaps};
use anyhow::Result;
use rayon::iter::{IndexedParallelIterator, IntoParallelRefIterator, ParallelIterator};
use rayon::{ThreadPool, ThreadPoolBuilder};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs, mem,
    path::{Path, PathBuf},
    sync::OnceLock,
    thread,
};

const MIN_DIRECTORIES_PER_TASK: usize = 4;
const MAX_DIRECTORY_READERS: usize = 8;

struct Cleanup<'a> {
    inputs: &'a BTreeMap<PathBuf, PathVersion>,
    input_directories: &'a BTreeSet<PathBuf>,
    preserve: &'a BTreeSet<PathBuf>,
    includes: Option<&'a [PathBuf]>,
    protected_parents: &'a HashSet<&'a Path>,
    readers: OnceLock<Option<ThreadPool>>,
}

#[derive(Default)]
struct Directory {
    populated: bool,
    children: Vec<PathBuf>,
    retained: Vec<(PathBuf, String)>,
    pending: Vec<ExtraEntry>,
}

struct ExtraEntry {
    name: PathBuf,
    is_directory: bool,
}

impl Directory {
    fn remove_or_descend(&mut self, checkout: &Path, entry: ExtraEntry) -> Result<()> {
        if entry.is_directory {
            self.children.push(entry.name);
        } else {
            filesystem::remove(&checkout.join(entry.name))?;
        }
        Ok(())
    }

    fn clean_unless_ignored(
        &mut self,
        checkout: &Path,
        entry: ExtraEntry,
        ignored: &BTreeSet<PathBuf>,
    ) -> Result<()> {
        if ignored.contains(&entry.name) {
            self.populated = true;
            Ok(())
        } else {
            self.remove_or_descend(checkout, entry)
        }
    }
}

impl Cleanup<'_> {
    fn walk(
        &self,
        source: &Path,
        checkout: &Path,
        repositories: &BTreeMap<PathBuf, CommitId>,
    ) -> Result<BTreeMap<PathBuf, String>> {
        let mut directories = Vec::new();
        let mut level = vec![PathBuf::new()];
        while !level.is_empty() {
            let start = directories.len();
            while !level.is_empty() {
                let contents = self.read_level(checkout, &level)?;
                let mut next = Vec::new();
                for (name, mut directory) in level.into_iter().zip(contents) {
                    next.append(&mut directory.children);
                    directories.push((name, directory));
                }
                level = next;
            }

            let pending = directories[start..]
                .iter()
                .flat_map(|(_, dir)| &dir.pending);
            let ignored = ignored::in_source(
                source,
                repositories,
                pending.map(|entry| ignored::Candidate {
                    name: &entry.name,
                    is_directory: entry.is_directory,
                }),
            )?;
            for (_, directory) in &mut directories[start..] {
                for entry in mem::take(&mut directory.pending) {
                    directory.clean_unless_ignored(checkout, entry, &ignored)?;
                }
                level.append(&mut directory.children);
            }
        }

        remove_empty_directories(checkout, directories)
    }

    fn read_level(&self, checkout: &Path, level: &[PathBuf]) -> Result<Vec<Directory>> {
        let read = |path: &PathBuf| self.clean_directory(checkout, path);
        if level.len() >= MAX_DIRECTORY_READERS * MIN_DIRECTORIES_PER_TASK
            && let Some(readers) = self.readers.get_or_init(directory_readers)
        {
            return readers.install(|| {
                level
                    .par_iter()
                    .with_min_len(MIN_DIRECTORIES_PER_TASK)
                    .map(read)
                    .collect()
            });
        }
        filesystem::batch::map_with_min_batch_size(level, MIN_DIRECTORIES_PER_TASK, read)
    }

    fn clean_directory(&self, checkout: &Path, prefix: &Path) -> Result<Directory> {
        let mut directory = Directory {
            populated: self.input_directories.contains(prefix),
            ..Directory::default()
        };
        for entry in fs::read_dir(checkout.join(prefix))? {
            let entry = entry?;
            let name = prefix.join(entry.file_name());
            if self.preserve.contains(&name) {
                let suffix = if entry.file_type()?.is_dir() { "/" } else { "" };
                let display = format!("{}{suffix}", name.display());
                directory.retained.push((name, display));
                directory.populated = true;
            } else if name == Path::new(".git") || self.inputs.contains_key(&name) {
                directory.populated = true;
            } else {
                let is_directory = entry.file_type()?.is_dir();
                let entry = ExtraEntry { name, is_directory };
                if self.can_keep_ignored(&entry.name) {
                    directory.pending.push(entry);
                } else {
                    directory.remove_or_descend(checkout, entry)?;
                }
            }
        }
        Ok(directory)
    }

    fn can_keep_ignored(&self, name: &Path) -> bool {
        self.includes.is_some_and(|includes| {
            !self.protected_parents.contains(name)
                && !includes.iter().any(|path| overlaps(name, path))
        })
    }
}

/// Removes stale checkout entries and returns the retained cache paths for the build report.
///
/// When the input signature matches the previous build, ignored files outside the mirrored
/// inputs can stay. Entries under explicitly included paths must match the source.
///
/// # Errors
///
/// Returns an error if Warm cannot classify an entry or remove it. Earlier removals may have
/// completed.
pub(super) fn clean_checkout(
    source: &Path,
    checkout: &Path,
    inventory: &Inventory,
    policy: &MirrorPolicy<'_>,
    reused_ignored: Option<&[PathBuf]>,
) -> Result<BTreeMap<PathBuf, String>> {
    let preserved = if policy.previous_signature.is_some() {
        policy.retain
    } else {
        policy.keep_on_reset
    };
    let mut preserve: BTreeSet<_> = preserved.iter().cloned().collect();
    preserve.extend(inventory.repositories.keys().map(|p| p.join(".git")));

    let mut protected = HashSet::new();
    if reused_ignored.is_some() {
        for name in inventory
            .files
            .keys()
            .chain(&inventory.directories)
            .chain(&preserve)
        {
            for parent in name.ancestors().skip(1) {
                if !protected.insert(parent) {
                    break;
                }
            }
        }
    }

    let cleanup = Cleanup {
        inputs: &inventory.files,
        input_directories: &inventory.directories,
        preserve: &preserve,
        includes: reused_ignored,
        protected_parents: &protected,
        readers: OnceLock::new(),
    };
    cleanup.walk(source, checkout, &inventory.repositories)
}

/// Prunes empty directories and returns the retained paths for the build report.
///
/// Pass parents before their children so a retained descendant keeps its ancestors.
fn remove_empty_directories(
    checkout: &Path,
    directories: Vec<(PathBuf, Directory)>,
) -> Result<BTreeMap<PathBuf, String>> {
    let mut kept = BTreeMap::new();
    let mut populated = HashSet::new();
    for (name, directory) in directories.into_iter().rev() {
        kept.extend(directory.retained);
        if let Some(parent) = name.parent() {
            let has_children = populated.remove(&name);
            if directory.populated || has_children {
                populated.insert(parent.to_owned());
            } else {
                fs::remove_dir(checkout.join(name))?;
            }
        }
    }
    Ok(kept)
}

fn directory_readers() -> Option<ThreadPool> {
    let available = thread::available_parallelism().ok()?.get();
    if available <= filesystem::batch::WORKER_COUNT {
        return None;
    }
    ThreadPoolBuilder::new()
        .num_threads(available.min(MAX_DIRECTORY_READERS))
        .build()
        .ok()
}
