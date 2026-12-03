pub(crate) mod batch;
pub(crate) mod cloning;
pub(crate) mod file_lock;
#[cfg(test)]
mod tests;

use std::fs::{self, File, Metadata, Permissions};
use std::io::{self, BufReader, BufWriter, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Serialize, de::DeserializeOwned};

/// Creates the directory and any missing parents with owner-only permissions.
///
/// # Errors
///
/// Returns an error if the directories cannot be created.
pub(crate) fn create_private_dir(path: &Path) -> Result<()> {
    Ok(fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?)
}

/// Reads metadata for the directory entry itself, including a symbolic link.
///
/// # Errors
///
/// Propagates filesystem errors other than a missing entry.
pub(crate) fn metadata(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(info) => Ok(Some(info)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Recognises an obstructed parent directory through any added error context.
pub(crate) fn is_not_a_directory(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|error| error.kind() == io::ErrorKind::NotADirectory)
}

/// Removes a file or directory tree if it exists.
///
/// # Errors
///
/// Returns an error if the entry cannot be inspected or removed.
pub(crate) fn remove(path: &Path) -> Result<()> {
    if let Some(entry) = metadata(path)? {
        if entry.is_dir() {
            fs::remove_dir_all(path)?;
        } else {
            fs::remove_file(path)?;
        }
    }

    Ok(())
}

/// Removes a Warm-owned path and its contents, making directories writable if needed.
///
/// # Errors
///
/// Returns a filesystem error on failure and may leave some directories with
/// broader owner permissions.
pub(crate) fn remove_private_tree(path: &Path) -> Result<()> {
    if let Err(error) = remove(path) {
        if !metadata(path)?.is_some_and(|m| m.is_dir()) {
            return Err(error);
        }
        make_writable(path)?;
        remove(path)?;
    }

    Ok(())
}

fn make_writable(path: &Path) -> Result<()> {
    let info = fs::symlink_metadata(path)?;
    if info.is_dir() {
        fs::set_permissions(path, Permissions::from_mode(info.mode() | 0o700))?;
        for entry in fs::read_dir(path)? {
            make_writable(&entry?.path())?;
        }
    }

    Ok(())
}

/// Reads a JSON record if it exists.
///
/// # Errors
///
/// Reports the file path if opening or decoding the record fails.
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| path.display().to_string()),
    };
    serde_json::from_reader(BufReader::new(file))
        .map(Some)
        .with_context(|| format!("Invalid record at {}", path.display()))
}

/// Atomically replaces a state file with the JSON representation of its value.
///
/// # Errors
///
/// Returns an error if serialisation fails or the replacement cannot be published.
pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("Missing state directory")?;
    let file = tempfile::NamedTempFile::new_in(parent)?;
    write_json_contents(file.as_file(), value)?;
    file.persist(path)?;
    Ok(())
}

/// Reads a zstd-compressed JSON inventory from an open file.
///
/// # Errors
///
/// Returns an error if the compressed stream or its JSON contents cannot be decoded.
pub(crate) fn read_compressed_json<T: DeserializeOwned>(file: File) -> Result<T> {
    let decoder = zstd::stream::read::Decoder::new(file)?;
    Ok(serde_json::from_reader(BufReader::new(decoder))?)
}

/// Publishes a zstd-compressed JSON inventory once the entire record has been written.
///
/// # Errors
///
/// Returns an error if serialisation, compression or the final rename fails.
pub(crate) fn write_compressed_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("Missing inventory directory")?;
    let file = tempfile::NamedTempFile::new_in(parent)?;
    let mut encoder = zstd::stream::write::Encoder::new(file.as_file(), 1)?;
    write_json_contents(&mut encoder, value)?;
    encoder.finish()?;
    file.persist(path)?;
    Ok(())
}

/// Writes a JSON value and flushes the destination before returning.
///
/// # Errors
///
/// Returns an error if encoding, writing or flushing fails.
pub(crate) fn write_json_contents(destination: impl Write, value: &impl Serialize) -> Result<()> {
    let mut writer = BufWriter::new(destination);
    serde_json::to_writer(&mut writer, value)?;
    writer.flush()?;
    Ok(())
}
