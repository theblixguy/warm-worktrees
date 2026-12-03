use std::{fmt, str::FromStr};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

/// The full hexadecimal ID of a Git commit, in the repository's object format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct CommitId(String);

impl CommitId {
    /// Borrows the full ID for a Git argument or a persistent record.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the first eight hexadecimal digits for display.
    pub(crate) fn abbreviated(&self) -> &str {
        &self.0[..8]
    }

    /// Returns the Git object format a checkout needs to fetch this commit.
    pub(crate) fn object_format(&self) -> &'static str {
        if self.0.len() == 40 { "sha1" } else { "sha256" }
    }
}

impl fmt::Display for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CommitId {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        Self::try_from(value.to_owned())
    }
}

impl TryFrom<String> for CommitId {
    type Error = anyhow::Error;

    fn try_from(value: String) -> Result<Self> {
        ensure!(
            matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "Invalid Git commit ID: {value:?}"
        );
        Ok(Self(value))
    }
}
