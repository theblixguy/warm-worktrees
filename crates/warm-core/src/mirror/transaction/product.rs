use super::{Product, Transaction};
use crate::{
    filesystem,
    mirror::{PathVersion, files::rename_exclusive, version},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

/// The destination and temporary files for one product in an export transaction.
pub(super) struct ExportPaths {
    to: PathBuf,
    pub(super) temp: PathBuf,
}

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String")]
struct EntryIdentity(String);

impl ExportPaths {
    /// Locates the destination and sibling staging directory for this transaction's product.
    ///
    /// # Errors
    ///
    /// Returns an error if the destination cannot be resolved within the source worktree.
    pub(super) fn new(tx: &Transaction, index: usize, product: &Product) -> Result<Self> {
        let to = product.name.resolve(&tx.source)?;
        let temp = to.with_file_name(format!(".warm-export-{}-{index}", tx.id));
        Ok(Self { to, temp })
    }

    /// Moves the previous product aside and installs the staged version, or leaves the destination
    /// vacant for a deletion.
    ///
    /// # Errors
    ///
    /// Returns an error if the destination changed or the staged product cannot be installed.
    pub(super) fn install(&self, product: &Product) -> Result<()> {
        fs::create_dir(self.publishing())?;
        if product.after != PathVersion::Absent {
            let id = identity(&self.stage())?.context("Missing staged output")?;
            filesystem::write_json(&self.publishing().join("product.json"), &id)?;
        }

        if product.before != PathVersion::Absent {
            rename_exclusive(&self.to, &self.backup())?;
            ensure!(
                version(&self.backup())? == product.before,
                "Output changed during build: {}",
                product.name.as_ref().display()
            );
        }

        if product.after != PathVersion::Absent {
            rename_exclusive(&self.stage(), &self.to)?;
        }

        Ok(())
    }

    /// Withdraws this transaction's product and restores the saved version where possible.
    ///
    /// # Errors
    ///
    /// Returns an error if recovery cannot proceed safely alongside a newer edit or a filesystem
    /// operation fails.
    pub(super) fn rollback(&self, product: &Product) -> Result<()> {
        let previous = filesystem::metadata(&self.backup())?.is_some();
        if !previous
            && (filesystem::metadata(&self.publishing())?.is_none()
                || product.before != PathVersion::Absent)
        {
            return Ok(());
        }

        let published = read_identity(&self.publishing().join("product.json"))?;
        let withdrawn = self.withdrawn();
        let cleared = if filesystem::metadata(&withdrawn)?.is_some() {
            filesystem::metadata(&self.to)?.is_none()
        } else {
            self.clear(product, published.as_ref())?
        };

        if filesystem::metadata(&withdrawn)?.is_some() {
            ensure!(
                matches_product(&withdrawn, product, published.as_ref())?,
                "An output changed during recovery. Move {} to a safe location, then retry recovery.",
                withdrawn.display()
            );
        }

        if previous {
            if !cleared {
                return Err(self.conflict());
            }
            rename_exclusive(&self.backup(), &self.to)?;
        }

        Ok(())
    }

    fn clear(&self, product: &Product, published: Option<&EntryIdentity>) -> Result<bool> {
        let Some(target) = filesystem::metadata(&self.to)? else {
            return Ok(true);
        };

        let staged = self.stage();
        let remaining = filesystem::metadata(&staged)?;

        if target.is_dir() && remaining.as_ref().is_some_and(fs::Metadata::is_dir) {
            if fs::read_dir(&self.to)?.next().transpose()?.is_some() {
                return Ok(false);
            }

            let Some(reservation) = read_identity(&self.publishing().join("directory.json"))?
            else {
                return Ok(false);
            };
            if identity(&self.to)?.as_ref() != Some(&reservation) {
                return Ok(false);
            }

            fs::remove_dir(&self.to)?;
            return Ok(true);
        }

        if (remaining.is_some() && identity(&staged)? != identity(&self.to)?)
            || !matches_product(&self.to, product, published)?
        {
            return Ok(false);
        }

        rename_exclusive(&self.to, &self.withdrawn())?;
        Ok(true)
    }

    /// Returns the directory that will contain the delivered product.
    ///
    /// # Errors
    ///
    /// Returns an error if the destination has no parent.
    pub(super) fn parent(&self) -> Result<&Path> {
        self.to.parent().context("Output has no parent directory")
    }

    /// Locates the new product before the transaction installs it.
    pub(super) fn stage(&self) -> PathBuf {
        self.temp.join("product")
    }

    fn backup(&self) -> PathBuf {
        self.temp.join("previous")
    }

    /// Locates the records used to identify a product during interrupted installation.
    pub(super) fn publishing(&self) -> PathBuf {
        self.temp.join("publishing")
    }

    fn withdrawn(&self) -> PathBuf {
        self.temp.join("withdrawn")
    }

    fn conflict(&self) -> anyhow::Error {
        anyhow::anyhow!(
            "Output has newer edits or an unverified directory. Move {} aside, then retry recovery. The export is saved at {}",
            self.to.display(),
            self.temp.display()
        )
    }
}

impl TryFrom<String> for EntryIdentity {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let mut fields = value.split(':');
        let valid = (0..3).all(|_| {
            fields
                .next()
                .is_some_and(|field| field.parse::<i128>().is_ok())
        }) && fields.next().is_none();
        if valid {
            Ok(Self(value))
        } else {
            Err("expected device, inode and creation time")
        }
    }
}

fn identity(path: &Path) -> Result<Option<EntryIdentity>> {
    let Some(info) = filesystem::metadata(path)? else {
        return Ok(None);
    };
    let nanos = info.created()?.duration_since(UNIX_EPOCH)?.as_nanos();
    Ok(Some(EntryIdentity(format!(
        "{}:{}:{nanos}",
        info.dev(),
        info.ino()
    ))))
}

fn read_identity(path: &Path) -> Result<Option<EntryIdentity>> {
    let Some(entry) = filesystem::metadata(path)? else {
        return Ok(None);
    };
    ensure!(
        entry.is_file(),
        "Expected an identity file at {}",
        path.display()
    );

    let value = serde_json::from_reader(std::io::BufReader::new(fs::File::open(path)?))
        .with_context(|| format!("Invalid entry identity at {}", path.display()))?;
    Ok(Some(value))
}

fn matches_product(
    path: &Path,
    product: &Product,
    published: Option<&EntryIdentity>,
) -> Result<bool> {
    Ok(product.after != PathVersion::Absent
        && published.is_some()
        && identity(path)?.as_ref() == published
        && version(path)? == product.after)
}
