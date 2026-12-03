mod index;
mod settings;

use super::{CommitId, Repo, git, output};
use anyhow::Result;
use index::ReviewIndex;
use settings::verification_paths;
use std::io::Write;

/// Prints changes to verification files against the base commit while keeping the worktree's index
/// intact.
///
/// # Errors
///
/// Returns an error if the revision, verification paths or diff cannot be read.
pub(crate) fn show(repo: &Repo, base: &str, additional: &[String]) -> Result<()> {
    let root = &repo.source;
    let hash = String::from_utf8(output(git(root)?.args([
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{base}^{{commit}}"),
    ]))?)?;
    let hash: CommitId = hash.trim_end().parse()?;
    let paths = verification_paths(root, &hash, additional)?;
    let index = ReviewIndex::from_commit(root, &hash)?;
    let others = index.include_worktree(&paths)?;
    let diff = output(
        index
            .command()?
            .args([
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--no-renames",
                "--ignore-submodules=none",
                hash.as_str(),
                "--",
            ])
            .args(&paths),
    )?;
    print_diff(&hash, &paths, &diff, &others)
}

fn print_diff(hash: &CommitId, paths: &[String], diff: &[u8], others: &str) -> Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(
        out,
        "Comparing with {hash}: {}",
        paths
            .iter()
            .map(serde_json::to_string)
            .collect::<Result<Vec<_>, _>>()?
            .join(", ")
    )?;
    if diff.is_empty() && others.is_empty() {
        writeln!(out, "No changes to the selected verification files.")?;
    } else {
        out.write_all(diff)?;
        out.write_all(others.as_bytes())?;
    }

    Ok(())
}
