use std::io;
use std::path::Path;
use std::process::Command;

use crate::repo::CommitId;
use crate::repo::path::{comparison_key, first_overlapping_name, resolve};
use anyhow::{Context, Result, bail, ensure};

/// Moves an entry only if its destination is still vacant.
///
/// # Errors
///
/// Returns an error if another writer claimed the destination or the rename fails.
pub(crate) fn rename_exclusive(source: &Path, destination: &Path) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};

    renameat_with(CWD, source, CWD, destination, RenameFlags::NOREPLACE)
        .map_err(io::Error::from)
        .context("Installing output without replacing a concurrent edit")
}

/// Checks whether the text encodes a full SHA-256 digest in hexadecimal.
pub(crate) fn is_sha256_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|c| c.is_ascii_hexdigit())
}

/// Runs a command and returns its standard output as UTF-8, preserving trailing newlines.
///
/// # Errors
///
/// Returns an error if the process cannot start, exits unsuccessfully or emits invalid UTF-8.
pub(crate) fn run(command: &mut Command) -> Result<String> {
    let output = command
        .output()
        .with_context(|| format!("Starting {command:?}"))?;
    if !output.status.success() {
        bail!(
            "{command:?} ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
    }

    String::from_utf8(output.stdout).context("Command produced invalid UTF-8")
}

/// Checks that output paths are safe to resolve and do not overlap tracked files.
///
/// # Errors
///
/// Returns an error for an invalid path, a conflict with the index or `HEAD`,
/// or a failed Git listing.
pub(crate) fn ensure_outputs_untracked(
    root: &Path,
    paths: impl IntoIterator<Item = impl AsRef<Path>>,
) -> Result<()> {
    let mut proposed = Vec::new();
    for path in paths {
        let path = path.as_ref();
        resolve(root, path)?;
        proposed.push(comparison_key(path));
    }
    if proposed.is_empty() {
        return Ok(());
    }

    let names = run(crate::repo::git(root)?.args(["ls-files", "--with-tree=HEAD", "-z"]))?;
    if let Some(name) = first_overlapping_name(names.split_terminator('\0'), &proposed) {
        bail!("Refusing to treat tracked path {name} as build output");
    }

    Ok(())
}

/// Resolves the checkout's current revision to a commit ID.
///
/// # Errors
///
/// Returns an error if Git cannot resolve `HEAD` to a commit.
pub(crate) fn head(root: &Path) -> Result<CommitId> {
    run(crate::repo::git(root)?.args(["rev-parse", "--verify", "HEAD^{commit}"]))?
        .trim_suffix('\n')
        .parse()
}

/// Checks that the source is still on the commit captured for this build.
///
/// # Errors
///
/// Returns an error if the revision changed or Git cannot read it.
pub(crate) fn verify_revision(root: &Path, commit: &CommitId) -> Result<()> {
    ensure!(
        head(root)? == *commit,
        "The source checkout changed revision during the build. Run the build again from the revision you want."
    );
    Ok(())
}
