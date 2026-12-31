use std::fs::{self, File};
use std::path::Path;

use anyhow::Result;

use crate::filesystem::file_lock;
use crate::repo::Repo;

/// Holds the repository pool lock until the returned file is dropped.
///
/// # Errors
///
/// Returns an error if the lock file cannot be opened or locked.
pub(crate) fn lock(repo: &Repo) -> Result<File> {
    file_lock::acquire(&repo.state.join("pool.lock"), file_lock::Access::Exclusive)
}

/// Lists numbered state entries in numeric order, preserving the prefix and dropping the suffix.
///
/// # Errors
///
/// Returns an error if the directory cannot be read or a matching number is out of range.
pub(super) fn ids(dir: &Path, prefix: &str, suffix: &str) -> Result<Vec<String>> {
    let mut rows = vec![];
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        let Some(n) = name
            .to_str()
            .and_then(|s| s.strip_circumfix(prefix, suffix))
        else {
            continue;
        };

        if !n.is_empty() && n.bytes().all(|x| x.is_ascii_digit()) {
            rows.push((n.parse::<u64>()?, format!("{prefix}{n}")));
        }
    }

    rows.sort();
    Ok(rows.into_iter().map(|(_, id)| id).collect())
}
