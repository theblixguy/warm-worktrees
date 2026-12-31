use std::{path::PathBuf, time::Duration};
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
    pub pool_size: Option<u32>,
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
