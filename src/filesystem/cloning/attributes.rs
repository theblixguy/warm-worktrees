use std::{fs::File, io};

use sha2::{Digest, Sha256};
use xattr::FileExt;

use super::platform;

/// Fingerprints the extended attributes and access permissions the platform copies with a clone.
///
/// # Errors
///
/// Returns an error if a copied attribute cannot be read.
pub(crate) fn fingerprint(file: &File) -> io::Result<Option<String>> {
    let mut hash = Sha256::new();
    let mut names: Vec<_> = file
        .list_xattr()?
        .filter(|name| platform::is_copyable(name))
        .collect();
    names.sort_unstable();
    let mut present = false;
    for name in names {
        if let Some(value) = file.get_xattr(&name)? {
            present = true;
            hash.update(b"xattr");
            for field in [name.as_encoded_bytes(), value.as_slice()] {
                hash.update(field.len().to_le_bytes());
                hash.update(field);
            }
        }
    }

    #[cfg(target_os = "macos")]
    if platform::hash_access_controls(file, &mut hash)? {
        present = true;
    }
    Ok(present.then(|| hex::encode(hash.finalize())))
}
