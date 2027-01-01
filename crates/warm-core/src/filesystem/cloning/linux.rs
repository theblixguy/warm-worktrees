use std::ffi::OsStr;
use std::fs::{self, File, FileTimes, Metadata, OpenOptions, Permissions};
use std::io;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::Path;

use tempfile::{Builder, NamedTempFile};
use xattr::FileExt;

const ACCESS_ACL: &[u8] = b"system.posix_acl_access";

/// Creates a copy-on-write clone of a file or reproduces a symbolic link at a vacant destination.
///
/// # Errors
///
/// Returns a filesystem error if cloning or preserving the entry's metadata fails.
pub(super) fn clone_entry(source: &Path, destination: &Path) -> io::Result<()> {
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let info = fs::symlink_metadata(source)?;
    if info.is_symlink() {
        let target = fs::read_link(source)?;
        let link = Builder::new().make_in(parent, |path| symlink(&target, path))?;
        fs::set_times_nofollow(link.path(), file_times(&info)?)?;
        link.persist_noclobber(destination)?;
        return Ok(());
    }

    let source = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(source)?;
    let info = source.metadata()?;
    if !info.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }

    let copy = NamedTempFile::new_in(parent)?;
    rustix::fs::ioctl_ficlone(copy.as_file(), &source).map_err(|error| match error {
        rustix::io::Errno::NOTTY => io::Error::new(io::ErrorKind::Unsupported, error),
        _ => error.into(),
    })?;
    copy_metadata(&source, copy.as_file(), &info)?;
    copy.persist_noclobber(destination)?;
    Ok(())
}

/// Copies directory metadata between open directory handles after the children have been
/// installed.
///
/// # Errors
///
/// Returns a filesystem error if the destination cannot receive the source attributes.
pub(super) fn copy_directory_metadata(source: &File, destination: &File) -> io::Result<()> {
    copy_metadata(source, destination, &source.metadata()?)
}

fn copy_metadata(source: &File, destination: &File, info: &Metadata) -> io::Result<()> {
    let mode = clone_mode(info);
    let permissions = destination.metadata()?.permissions();
    if permissions.mode() & 0o200 == 0 {
        destination.set_permissions(Permissions::from_mode(permissions.mode() | 0o200))?;
    }
    for name in destination.list_xattr()?.filter(|name| is_copyable(name)) {
        if source.get_xattr(&name)?.is_none() {
            destination.remove_xattr(name)?;
        }
    }
    let mut attributes: Vec<_> = source
        .list_xattr()?
        .filter(|name| is_copyable(name))
        .collect();
    // Applying the access ACL can revoke the owner's permission to write user attributes.
    attributes.sort_by_key(|name| name.as_encoded_bytes() == ACCESS_ACL);
    for name in attributes {
        if let Some(value) = source.get_xattr(&name)? {
            destination.set_xattr(name, &value)?;
        }
    }

    destination.set_permissions(Permissions::from_mode(mode))?;
    destination.set_times(file_times(info)?)
}

/// Selects the extended attributes that Linux allows Warm to reproduce on a clone.
pub(super) fn is_copyable(name: &OsStr) -> bool {
    let name = name.as_encoded_bytes();
    name.starts_with(b"user.") || matches!(name, ACCESS_ACL | b"system.posix_acl_default")
}

pub(super) fn clone_mode(info: &Metadata) -> u32 {
    let mode = info.permissions().mode();
    if info.is_file() { mode & !0o6000 } else { mode }
}

fn file_times(info: &Metadata) -> io::Result<FileTimes> {
    Ok(FileTimes::new()
        .set_accessed(info.accessed()?)
        .set_modified(info.modified()?))
}
