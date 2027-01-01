use std::fmt;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::str::FromStr;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest, Sha256};

use super::files::is_sha256_digest;
use crate::filesystem::{self, batch, cloning::attributes};

const INVALID_VERSION: &str = "invalid stored path version";

/// Records what occupied a path so publication and recovery can recognise an intervening edit.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(crate) enum PathVersion {
    Absent,
    File(ContentVersion),
    Directory(ContentVersion),
    Symlink {
        target: String,
        attributes: Option<String>,
    },
}

/// A file or directory’s permissions and a digest of its contents and copied attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContentVersion {
    mode: u32,
    digest: Box<str>,
}

impl fmt::Display for ContentVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.mode, self.digest)
    }
}

impl FromStr for ContentVersion {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (mode, digest) = value.split_once(':').ok_or(INVALID_VERSION)?;
        if !is_sha256_digest(digest) {
            return Err(INVALID_VERSION);
        }
        let mode = match mode.as_bytes() {
            [b'0'] | [b'1'..=b'9', ..] => mode.parse().map_err(|_| INVALID_VERSION)?,
            _ => return Err(INVALID_VERSION),
        };
        Ok(Self {
            mode,
            digest: digest.into(),
        })
    }
}

impl fmt::Display for PathVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absent => f.write_str("absent"),
            Self::File(contents) => write!(f, "file:{contents}"),
            Self::Directory(contents) => write!(f, "directory:{contents}"),
            Self::Symlink {
                target,
                attributes: None,
            } => write!(f, "link:{target}"),
            Self::Symlink {
                target,
                attributes: Some(attrs),
            } => write!(f, "attributed-link:{attrs}:{target}"),
        }
    }
}

impl Serialize for PathVersion {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl TryFrom<String> for PathVersion {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.split_once(':') {
            None if value == "absent" => Ok(Self::Absent),
            Some(("file", contents)) => Ok(Self::File(contents.parse()?)),
            Some(("directory", contents)) => Ok(Self::Directory(contents.parse()?)),
            Some(("link", target)) => Ok(Self::Symlink {
                target: target.to_owned(),
                attributes: None,
            }),
            Some(("attributed-link", contents)) => {
                let (attrs, target) = contents.split_once(':').ok_or(INVALID_VERSION)?;
                if !is_sha256_digest(attrs) {
                    return Err(INVALID_VERSION);
                }
                Ok(Self::Symlink {
                    target: target.to_owned(),
                    attributes: Some(attrs.to_owned()),
                })
            }
            _ => Err(INVALID_VERSION),
        }
    }
}

/// Reads a path without following symlinks and hashes directory entries recursively.
///
/// # Errors
///
/// Returns an error if an entry cannot be read or has an unsupported file type.
pub(crate) fn version(path: &Path) -> Result<PathVersion> {
    let Some(info) = filesystem::metadata(path)? else {
        return Ok(PathVersion::Absent);
    };

    if info.is_symlink() {
        return symlink_version(path);
    }

    if info.is_file() {
        return file_version(path);
    }
    ensure!(info.is_dir(), "Unsupported file type at {}", path.display());
    Ok(PathVersion::Directory(directory_contents(
        path,
        info.mode(),
    )?))
}

/// Reads a symbolic link's target as written, including relative components.
///
/// # Errors
///
/// Returns an error if the link cannot be read or its target is not UTF-8.
pub(super) fn symlink_version(path: &Path) -> Result<PathVersion> {
    let target = fs::read_link(path)?;
    let target = target
        .to_str()
        .with_context(|| format!("Symlink target at {} is not UTF-8", path.display()))?;
    #[cfg(target_os = "macos")]
    let attributes = attributes::fingerprint(
        &OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_SYMLINK)
            .open(path)?,
    )?;
    #[cfg(target_os = "linux")]
    let attributes = None;
    Ok(PathVersion::Symlink {
        target: target.to_owned(),
        attributes,
    })
}

/// Hashes a regular file and records its permission bits without following a final symlink.
///
/// # Errors
///
/// Returns an error if the entry cannot be opened as a regular file or read to completion.
pub(super) fn file_version(path: &Path) -> Result<PathVersion> {
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let opened = input.metadata()?;
    ensure!(
        opened.is_file(),
        "Unsupported file type at {}",
        path.display()
    );

    let mut hash = digest_io::IoWrapper(Sha256::new());
    io::copy(&mut input, &mut hash)?;
    Ok(PathVersion::File(ContentVersion {
        mode: opened.mode() & 0o1777,
        digest: content_digest(hash.0, &input)?,
    }))
}

fn directory_contents(path: &Path, mode: u32) -> Result<ContentVersion> {
    let mut names = fs::read_dir(path)?
        .map(|e| e.map(|e| e.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    // Recovery journals depend on this UTF-16 filename order.
    names.sort_unstable_by(|left, right| {
        left.to_string_lossy()
            .encode_utf16()
            .cmp(right.to_string_lossy().encode_utf16())
    });
    let mut hash = Sha256::new();
    for group in names.chunks(batch::DIRECTORY_CHUNK_SIZE) {
        let versions = batch::map_directory(group, batch::MIN_ENTRIES_PER_TASK, |name| {
            version(&path.join(name))
        })?;
        for (name, child) in group.iter().zip(versions) {
            hash.update(serde_json::to_vec(&(
                name.to_str().context("Product name is not UTF-8")?,
                child,
            ))?);
        }
    }

    Ok(ContentVersion {
        mode: mode & 0o7777,
        digest: content_digest(
            hash,
            &OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(path)?,
        )?,
    })
}

fn content_digest(contents: Sha256, file: &fs::File) -> Result<Box<str>> {
    let digest = contents.finalize();
    let Some(attributes) = attributes::fingerprint(file)? else {
        return Ok(hex::encode(digest).into());
    };
    let combined = Sha256::new()
        .chain_update(b"warm-content-and-attributes")
        .chain_update(digest)
        .chain_update(attributes)
        .finalize();
    Ok(hex::encode(combined).into())
}
