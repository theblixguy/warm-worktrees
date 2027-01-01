use serde::Deserialize;
use std::{path::PathBuf, str::FromStr, time::Duration};

/// The number of build checkouts a repository can use, from 1 to 128.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(try_from = "u32")]
pub struct PoolSize(u32);

/// Controls whether Warm captures a log or connects the build directly to the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Logging {
    Raw,
    Capture,
}

/// Checkout selection, logging and output delivery settings for a managed build.
#[derive(Debug)]
pub struct Options {
    pub pool_size: Option<PoolSize>,
    pub wait: Duration,
    pub outputs: Vec<PathBuf>,
    pub symbols: Vec<PathBuf>,
    pub logging: Logging,
    pub write_back: bool,
}

/// The output format for commands that support both terminal text and JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Format {
    Text,
    Json,
}

impl TryFrom<u32> for PoolSize {
    type Error = &'static str;

    fn try_from(count: u32) -> Result<Self, Self::Error> {
        if (1..=128).contains(&count) {
            Ok(Self(count))
        } else {
            Err("poolSize must be an integer from 1 to 128")
        }
    }
}

impl FromStr for PoolSize {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value
            .parse::<u32>()
            .map_err(|_| "Expected a pool size")?
            .try_into()
    }
}

impl From<PoolSize> for u32 {
    fn from(size: PoolSize) -> Self {
        size.0
    }
}
