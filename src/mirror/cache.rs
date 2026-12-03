mod optional_file_key {
    use serde::{Deserialize, Deserializer, Serializer};

    use super::FileKey;

    /// Writes an absent file key as the empty string used in saved inventories.
    ///
    /// # Errors
    ///
    /// Propagates an error from the serializer if it cannot write the string.
    #[expect(clippy::ref_option, reason = "Serde passes the field by reference.")]
    pub(super) fn serialize<S: Serializer>(
        key: &Option<FileKey>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(key.as_ref().map_or("", FileKey::as_str))
    }

    /// Reads an empty inventory key as absent so the next scan checks the file contents.
    ///
    /// # Errors
    ///
    /// Returns a decoding error if the field cannot be read as a string.
    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<FileKey>, D::Error> {
        Ok(FileKey::from_saved(String::deserialize(deserializer)?))
    }
}

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::PathVersion;
use super::metadata::{Entry, FileKey};
use crate::filesystem;
use crate::repo::CommitId;

/// The expected input version and the checkout metadata that last confirmed it.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct FileRecord {
    pub digest: PathVersion,
    #[serde(with = "optional_file_key")]
    pub checkout: Option<FileKey>,
}

/// The commit, index identity and file versions recorded after a checkout sync.
#[derive(Default, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Manifest {
    #[serde(with = "optional_file_key")]
    pub index: Option<FileKey>,
    pub commit: Option<CommitId>,
    pub entries: Vec<(PathBuf, FileRecord)>,
}

/// An input version paired with the source metadata used to decide when to rehash it.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct SourceRecord {
    #[serde(with = "optional_file_key")]
    source: Option<FileKey>,
    digest: PathVersion,
}

/// Source file versions that Warm can reuse while the recorded metadata matches.
#[derive(Default)]
pub(super) struct SourceCache {
    entries: HashMap<PathBuf, SourceRecord>,
    changed: bool,
}

impl Manifest {
    /// Loads the checkout manifest, starting fresh when it is absent or has an obsolete shape.
    ///
    /// # Errors
    ///
    /// Returns an error if the inventory cannot be read, decompressed or parsed as JSON.
    pub(super) fn open(path: &Path) -> Result<Self> {
        match load::<Self>(path) {
            Ok(manifest) if manifest.commit.is_some() => Ok(manifest),
            Ok(_) => Ok(Self::default()),
            Err(error)
                if error
                    .downcast_ref::<serde_json::Error>()
                    .is_some_and(serde_json::Error::is_data) =>
            {
                load::<serde::de::IgnoredAny>(path)?;
                Ok(Self::default())
            }
            Err(error) => Err(error),
        }
    }
}

impl SourceCache {
    /// Loads cached file versions for a source worktree, starting empty on the first scan.
    ///
    /// # Errors
    ///
    /// Returns an error if the saved inventory cannot be read or decoded.
    pub(super) fn open(path: &Path) -> Result<Self> {
        let entries: Vec<(PathBuf, SourceRecord)> = load(path)?;
        Ok(Self {
            entries: entries.into_iter().collect(),
            changed: false,
        })
    }

    /// Indicates whether any previous source file versions are available for reuse.
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the previous file count used to size the next worktree scan.
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns the input version, reusing a cached digest when the source has a matching file key.
    ///
    /// # Errors
    ///
    /// Returns an error if the entry needs a fresh fingerprint and Warm cannot read it.
    pub(super) fn read(&self, name: &Path, entry: &Entry) -> Result<SourceRecord> {
        let source = entry.key();
        let digest = match self.entries.get(name) {
            Some(record) if source.is_some() && record.source == source => record.digest.clone(),
            _ => entry.input_version()?,
        };
        Ok(SourceRecord { source, digest })
    }

    /// Remembers the inspected source entry and returns its content version for the mirror
    /// inventory.
    pub(super) fn record(&mut self, name: &Path, record: SourceRecord) -> PathVersion {
        if self.entries.get(name) == Some(&record) {
            return record.digest;
        }
        let digest = record.digest.clone();
        self.entries.insert(name.to_owned(), record);
        self.changed = true;
        digest
    }

    /// Saves versions for the current input set when entries have changed or disappeared.
    ///
    /// # Errors
    ///
    /// Returns an error if the updated inventory cannot be written.
    pub(super) fn finish(self, path: &Path, files: &BTreeMap<PathBuf, PathVersion>) -> Result<()> {
        if !self.changed && self.entries.len() == files.len() {
            return Ok(());
        }
        let records = files
            .keys()
            .filter_map(|name| self.entries.get(name).map(|record| (name, record)))
            .collect::<Vec<_>>();
        filesystem::write_compressed_json(path, &records)
    }
}

fn load<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(e.into()),
    };
    filesystem::read_compressed_json(file)
        .with_context(|| format!("Reading inventory {}", path.display()))
}
