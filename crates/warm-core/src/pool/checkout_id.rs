use std::{fmt, path::Path};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use super::state::ids;
use crate::repo::Repo;

const PREFIX: &str = "build-";

/// The directory name of a numbered build checkout, also used to identify its saved state.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct BuildCheckoutId(String);

impl BuildCheckoutId {
    /// Names the checkout for a pool slot.
    pub(super) fn new(number: u32) -> Self {
        Self(format!("{PREFIX}{number}"))
    }

    /// Lists the checkouts with an ownership record, in numeric order.
    ///
    /// # Errors
    ///
    /// Returns an error if an ownership record cannot be listed or numbered.
    pub(super) fn owned(repo: &Repo) -> Result<Vec<Self>> {
        Ok(ids(&repo.state, PREFIX, ".owned")?
            .into_iter()
            .map(Self)
            .collect())
    }

    /// Returns the directory name as it appears on disk.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the checkout number with its original spelling.
    pub(super) fn number(&self) -> &str {
        &self.0[PREFIX.len()..]
    }

    /// Reads the numeric suffix of a build checkout directory name.
    pub(crate) fn number_in(name: &str) -> Option<&str> {
        name.strip_prefix(PREFIX)
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    }
}

impl TryFrom<String> for BuildCheckoutId {
    type Error = anyhow::Error;

    fn try_from(name: String) -> Result<Self> {
        ensure!(
            Self::number_in(&name).is_some(),
            "Invalid checkout ID {name}"
        );
        Ok(Self(name))
    }
}

impl AsRef<Path> for BuildCheckoutId {
    fn as_ref(&self) -> &Path {
        Path::new(self.as_str())
    }
}

impl fmt::Display for BuildCheckoutId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
