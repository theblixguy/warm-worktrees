use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::{CheckoutSync, PathVersion, inventory::Inventory, transaction::Product, version};
use crate::filesystem;
use crate::repo::{
    CommitId, Repo,
    path::{RepositoryPath, resolve},
};

/// The build's source edits accepted for publication and the paths kept due to conflicts.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct WriteBack {
    pub(crate) written: Vec<PathBuf>,
    pub(crate) conflicts: Vec<PathBuf>,
}

/// Compares checkout edits with the original inputs and returns the products eligible for
/// write-back.
///
/// # Errors
///
/// Returns an error if the inputs cannot be inventoried or a proposed change cannot be checked.
pub(super) fn source_changes(
    repo: &Repo,
    checkout: &Path,
    sync: &CheckoutSync,
) -> Result<(Vec<Product>, WriteBack)> {
    let current = Inventory::collect(checkout, &sync.excluded, &[])?;
    let names: BTreeSet<_> = sync.records.keys().chain(current.files.keys()).collect();

    let mut products = vec![];
    let mut changes = WriteBack::default();

    for name in names {
        if sync.excluded.iter().any(|p| name.starts_with(p)) {
            continue;
        }

        let before = sync.records.get(name).unwrap_or(&PathVersion::Absent);
        let after = file_version(checkout, name)?;

        if after.as_ref() == Some(before) {
            continue;
        }

        let source = file_version(&repo.source, name)?;
        if source == after {
            continue;
        }

        let Some(after) = after.filter(|v| !matches!(v, PathVersion::Symlink { .. })) else {
            changes.conflicts.push(name.clone());
            continue;
        };

        if source.as_ref() != Some(before) || matches!(before, PathVersion::Symlink { .. }) {
            changes.conflicts.push(name.clone());
            continue;
        }

        products.push(Product {
            name: RepositoryPath::try_from(name.clone())?,
            before: before.to_owned(),
            after,
        });
    }

    omit_ignored_additions(&repo.source, &current.repositories, &mut products)?;
    changes.written = products
        .iter()
        .map(|p| p.name.as_ref().to_owned())
        .collect();

    Ok((products, changes))
}

fn file_version(root: &Path, name: &Path) -> Result<Option<PathVersion>> {
    match resolve(root, name) {
        Ok(path)
            if filesystem::metadata(&path)?.is_some_and(|m| !m.is_file() && !m.is_symlink()) =>
        {
            Ok(None)
        }
        Ok(path) => Ok(Some(version(&path)?)),
        Err(error) if filesystem::is_not_a_directory(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

fn omit_ignored_additions(
    source: &Path,
    nested: &BTreeMap<PathBuf, CommitId>,
    products: &mut Vec<Product>,
) -> Result<()> {
    let additions = products.iter().filter(|p| p.before == PathVersion::Absent);
    let ignored = super::ignored::in_source(
        source,
        nested,
        additions.map(|p| super::ignored::Candidate {
            name: p.name.as_ref(),
            is_directory: false,
        }),
    )?;
    products.retain(|p| !ignored.contains(p.name.as_ref()));
    Ok(())
}
