pub(crate) mod attributes;
#[cfg_attr(target_os = "linux", path = "cloning/linux.rs")]
#[cfg_attr(target_os = "macos", path = "cloning/macos.rs")]
mod platform;

use rayon::iter::{ParallelBridge, ParallelIterator};
use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;

use super::batch;
use anyhow::{Context, Result, ensure};

#[derive(Debug)]
/// Identifies a clone the filesystem cannot perform between these paths.
pub(crate) struct CloneUnsupported(String);

impl std::fmt::Display for CloneUnsupported {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{}. Both paths must be on the same volume and it must support copy-on-write clones",
            self.0
        )
    }
}

/// Clones a regular file or copies a symbolic link to a new path.
///
/// # Errors
///
/// Returns an error if the destination exists, the filesystem cannot clone the
/// file or the entry's metadata cannot be copied.
pub(crate) fn clone_entry(source: &Path, destination: &Path) -> Result<()> {
    platform::clone_entry(source, destination).map_err(|error| {
        let message = format!(
            "Could not clone {} to {}",
            source.display(),
            destination.display()
        );
        match error.kind() {
            io::ErrorKind::Unsupported | io::ErrorKind::CrossesDevices => {
                anyhow::Error::new(error).context(CloneUnsupported(message))
            }
            _ => anyhow::Error::new(error).context(message),
        }
    })
}

/// Clones a file or directory tree, preserving symbolic links and directory metadata.
///
/// # Errors
///
/// Returns an error if an entry cannot be cloned or the destination exists.
pub(crate) fn clone_tree(from: &Path, to: &Path) -> Result<()> {
    let kind = fs::symlink_metadata(from)?.file_type();
    if kind.is_file() || kind.is_symlink() {
        return clone_entry(from, to);
    }
    ensure!(kind.is_dir(), "Unsupported file type at {}", from.display());
    batch::run(|| clone_directory(from, to))
}

fn clone_directory(source: &Path, destination: &Path) -> Result<()> {
    fs::DirBuilder::new().mode(0o700).create(destination)?;
    fs::read_dir(source)?
        .par_bridge()
        .try_for_each(|entry| -> Result<()> {
            let entry = entry?;
            let from = entry.path();
            let to = destination.join(entry.file_name());
            let kind = entry.file_type()?;
            if kind.is_dir() {
                clone_directory(&from, &to)
            } else {
                ensure!(
                    kind.is_file() || kind.is_symlink(),
                    "Unsupported file type at {}",
                    from.display()
                );
                clone_entry(&from, &to)
            }
        })?;
    copy_directory_metadata(source, destination)
}

/// Copies directory attributes after the destination's children have been installed.
///
/// # Errors
///
/// Returns an error if either path is a symbolic link or the attributes cannot be copied.
pub(crate) fn copy_directory_metadata(from: &Path, to: &Path) -> Result<()> {
    let open = |path| {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
    };
    platform::copy_directory_metadata(&open(from)?, &open(to)?).with_context(|| {
        format!(
            "Copying directory attributes from {} to {}",
            from.display(),
            to.display()
        )
    })
}

// The journal omits modification times, ownership, link counts and set-ID bits on files.
// Reading a file to verify it can change its access time.
pub(crate) fn matching_metadata(from: &Path, to: &Path) -> Result<bool> {
    let source = from.symlink_metadata()?;
    let destination = to.symlink_metadata()?;
    if source.mode() != destination.mode()
        || source.mode() != platform::clone_mode(&source)
        || source.uid() != destination.uid()
        || source.uid() != rustix::process::geteuid().as_raw()
        || source.gid() != destination.gid()
        || source.dev() != destination.dev()
        || source.ino() == destination.ino()
        || source.modified()? != destination.modified()?
    {
        return Ok(false);
    }
    #[cfg(target_os = "linux")]
    if xattr::list(to)?.any(|name| name == "security.capability") {
        return Ok(false);
    }
    if source.is_file() {
        return Ok(source.nlink() == 1 && destination.nlink() == 1);
    }
    if !source.is_dir() {
        return Ok(false);
    }
    let compare = |name: io::Result<std::ffi::OsString>| {
        let name = name?;
        matching_metadata(&from.join(&name), &to.join(name))
    };
    let mut names = Vec::new();
    for entry in fs::read_dir(from)? {
        names.push(entry.map(|entry| entry.file_name()));
        if names.len() == batch::DIRECTORY_CHUNK_SIZE
            && !batch::all_entries(std::mem::take(&mut names), compare)?
        {
            return Ok(false);
        }
    }
    batch::all_entries(names, compare)
}
