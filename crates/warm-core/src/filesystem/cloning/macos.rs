use std::ffi::{CString, OsStr};
use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use sha2::{Digest, Sha256};

/// The fixed attributes precede the ACL bytes in the buffer returned by Darwin.
#[repr(C)]
struct AccessControls {
    size: u32,
    flags: u32,
    acl: libc::attrreference_t,
    // Darwin fits its largest extended ACL in one page (sys/acl.h).
    bytes: [u8; 4096],
}

/// Creates a file clone or copies a symbolic link with its metadata to a vacant destination.
///
/// # Errors
///
/// Returns a filesystem error if the system cannot create the copy with the required attributes.
pub(super) fn clone_entry(source: &Path, destination: &Path) -> io::Result<()> {
    // Use the values from sys/clonefile.h until libc exposes these flags.
    const CLONE_NOFOLLOW: u32 = 0x0001;
    const CLONE_ACL: u32 = 0x0004;

    let source_path = CString::new(source.as_os_str().as_bytes())?;
    let destination_path = CString::new(destination.as_os_str().as_bytes())?;
    let is_file_or_link = fs::symlink_metadata(source)
        .is_ok_and(|metadata| metadata.is_file() || metadata.is_symlink());

    if is_file_or_link {
        // SAFETY: Both paths are live NUL-terminated strings.
        let result = unsafe {
            libc::clonefile(
                source_path.as_ptr(),
                destination_path.as_ptr(),
                CLONE_NOFOLLOW | CLONE_ACL,
            )
        };
        if result == 0 {
            return Ok(());
        }
    }

    let flags = libc::COPYFILE_METADATA
        | libc::COPYFILE_DATA
        | libc::COPYFILE_CLONE_FORCE
        | libc::COPYFILE_EXCL
        | libc::COPYFILE_NOFOLLOW;

    // SAFETY: Both paths are live NUL-terminated strings. A null state selects the system default.
    let result = unsafe {
        libc::copyfile(
            source_path.as_ptr(),
            destination_path.as_ptr(),
            std::ptr::null_mut(),
            flags,
        )
    };

    check_copy(result)
}

/// Applies the source directory's metadata to the open destination directory.
///
/// # Errors
///
/// Returns the system error if the metadata copy fails.
pub(super) fn copy_directory_metadata(source: &File, destination: &File) -> io::Result<()> {
    // SAFETY: Both descriptors refer to open directories. A null state selects the system default.
    let result = unsafe {
        libc::fcopyfile(
            source.as_raw_fd(),
            destination.as_raw_fd(),
            std::ptr::null_mut(),
            libc::COPYFILE_METADATA,
        )
    };

    check_copy(result)
}

pub(super) fn clone_mode(source: &fs::Metadata) -> u32 {
    source.permissions().mode() & !0o6000
}

/// macOS assigns provenance when a process creates a file.
pub(super) fn is_copyable(name: &OsStr) -> bool {
    name != "com.apple.provenance"
}

/// Adds the extended ACL and user flags to the clone fingerprint if either is set.
///
/// # Errors
///
/// Returns an error if the filesystem cannot report access controls.
pub(super) fn hash_access_controls(file: &File, hash: &mut Sha256) -> io::Result<bool> {
    let mut request = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_FLAGS | libc::ATTR_CMN_EXTENDED_SECURITY,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut result = AccessControls {
        size: 0,
        flags: 0,
        acl: libc::attrreference_t {
            attr_dataoffset: 0,
            attr_length: 0,
        },
        bytes: [0; 4096],
    };
    // SAFETY: Darwin writes the requested attributes in order to the live C-layout buffer.
    let status = unsafe {
        libc::fgetattrlist(
            file.as_raw_fd(),
            (&raw mut request).cast(),
            (&raw mut result).cast(),
            size_of::<AccessControls>(),
            libc::FSOPT_REPORT_FULLSIZE,
        )
    };
    check_copy(status)?;

    let invalid_acl = || io::Error::new(io::ErrorKind::InvalidData, "Invalid Darwin ACL length");
    let length = usize::try_from(result.acl.attr_length).map_err(|_| invalid_acl())?;
    let header = std::mem::offset_of!(AccessControls, bytes);
    let reference = std::mem::offset_of!(AccessControls, acl);
    let acl = result
        .bytes
        .get(..length)
        .filter(|_| {
            length == 0
                || (usize::try_from(result.acl.attr_dataoffset) == Ok(header - reference)
                    && usize::try_from(result.size) == Ok(header + length))
        })
        .ok_or_else(invalid_acl)?;
    let flags = result.flags
        & (libc::UF_NODUMP
            | libc::UF_IMMUTABLE
            | libc::UF_APPEND
            | libc::UF_OPAQUE
            | libc::UF_HIDDEN);
    if flags == 0 && acl.is_empty() {
        return Ok(false);
    }
    hash.update(b"darwin-access");
    hash.update(flags.to_le_bytes());
    hash.update(acl);
    Ok(true)
}

fn check_copy(result: libc::c_int) -> io::Result<()> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
