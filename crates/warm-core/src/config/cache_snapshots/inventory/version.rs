use rustix::fs::{FileType, Stat};
use std::fmt;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize, Serializer};

/// A cached entry's kind and filesystem identity, including a marker for trimmed directories.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(try_from = "String")]
pub(super) enum Version {
    Directory(FileMetadata),
    File(FileMetadata),
    Symlink(FileMetadata),
    TrimmedDirectory,
}

/// The identity and change information used to compare entries across cache inventories.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FileMetadata {
    device: u64,
    inode: u64,
    changed_ns: i128,
    size: u64,
}

impl Version {
    /// Builds a cache entry version from the entry's own metadata, including metadata for a symbolic
    /// link.
    ///
    /// # Errors
    ///
    /// Returns an error for a special file that Warm cannot copy.
    pub(super) fn from_metadata(entry: &Stat) -> Result<Self> {
        let metadata = FileMetadata {
            #[cfg(target_os = "macos")]
            device: u64::from(entry.st_dev.cast_unsigned()),
            #[cfg(target_os = "linux")]
            device: entry.st_dev,
            inode: entry.st_ino,
            changed_ns: i128::from(entry.st_ctime) * 1_000_000_000
                + i128::from(entry.st_ctime_nsec),
            size: entry.st_size.try_into()?,
        };
        match FileType::from_raw_mode(entry.st_mode) {
            FileType::Directory => Ok(Self::Directory(metadata)),
            FileType::RegularFile => Ok(Self::File(metadata)),
            FileType::Symlink => Ok(Self::Symlink(metadata)),
            _ => bail!("Cache contains a special file"),
        }
    }

    /// Recognises both complete and trimmed cache directories.
    pub(super) fn is_directory(&self) -> bool {
        matches!(self, Self::Directory(_) | Self::TrimmedDirectory)
    }

    /// Checks whether both versions identify the same directory on the same device.
    pub(super) fn same_directory(&self, other: &Self) -> bool {
        matches!((self, other), (Self::Directory(a), Self::Directory(b))
            if a.device == b.device && a.inode == b.inode)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, metadata) = match self {
            Self::Directory(metadata) => ('d', metadata),
            Self::File(metadata) => ('f', metadata),
            Self::Symlink(metadata) => ('l', metadata),
            Self::TrimmedDirectory => return f.write_str("d:trimmed"),
        };
        let FileMetadata {
            device,
            inode,
            changed_ns,
            size,
        } = metadata;
        write!(f, "{kind}:{device}:{inode}:{changed_ns}:{size}")
    }
}

impl Serialize for Version {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl TryFrom<String> for Version {
    type Error = anyhow::Error;

    fn try_from(value: String) -> Result<Self> {
        if value == "d:trimmed" {
            return Ok(Self::TrimmedDirectory);
        }

        let mut fields = value.split(':');
        let mut field = || fields.next().context("Incomplete cache inventory version");
        let kind = field()?;
        let metadata = FileMetadata {
            device: field()?.parse()?,
            inode: field()?.parse()?,
            changed_ns: field()?.parse()?,
            size: field()?.parse()?,
        };
        ensure!(
            fields.next().is_none(),
            "Unexpected field in cache inventory version"
        );
        match kind {
            "d" => Ok(Self::Directory(metadata)),
            "f" => Ok(Self::File(metadata)),
            "l" => Ok(Self::Symlink(metadata)),
            _ => bail!("Unknown cache inventory entry kind: {kind}"),
        }
    }
}
