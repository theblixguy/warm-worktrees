use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::{self, BufWriter, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::filesystem;
use crate::repo::{CommitId, clear_repository_git_env};

/// Git needs the checkout entry’s type to match directory patterns when the source path is absent.
pub(super) struct Candidate<'a> {
    pub(super) name: &'a Path,
    pub(super) is_directory: bool,
}

/// Checks paths against the ignore rules in their source worktree, including nested repositories.
///
/// # Errors
///
/// Returns an error if Git cannot check the paths.
pub(super) fn in_source<'a>(
    source: &Path,
    nested: &BTreeMap<PathBuf, CommitId>,
    entries: impl IntoIterator<Item = Candidate<'a>>,
) -> Result<BTreeSet<PathBuf>> {
    let mut groups = BTreeMap::<&Path, Vec<Candidate<'_>>>::new();
    for mut entry in entries {
        let prefix = entry
            .name
            .ancestors()
            .find(|p| nested.contains_key(*p))
            .unwrap_or(Path::new(""));
        entry.name = entry.name.strip_prefix(prefix)?;
        groups.entry(prefix).or_default().push(entry);
    }

    let mut ignored = BTreeSet::new();
    for (prefix, entries) in groups {
        let root = source.join(prefix);
        if !prefix.is_empty()
            && (!filesystem::metadata(&root)?.is_some_and(|m| m.is_dir())
                || filesystem::metadata(&root.join(".git"))?.is_none())
        {
            ignored.extend(entries.into_iter().map(|entry| prefix.join(entry.name)));
            continue;
        }

        let output = check_ignore(&root, entries)?;
        for name in output.split(|&c| c == 0).filter(|name| !name.is_empty()) {
            let name = Path::new(OsStr::from_bytes(name));
            ignored.insert(prefix.join(name.strip_prefix(".").unwrap_or(name)));
        }
    }

    Ok(ignored)
}

fn check_ignore(root: &Path, entries: Vec<Candidate<'_>>) -> Result<Vec<u8>> {
    let mut command = Command::new("git");
    clear_repository_git_env(&mut command)?;

    let mut child = command
        .arg("-C")
        .arg(root)
        .args(["check-ignore", "--stdin", "-z"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdin = child.stdin.take().context("Missing Git input pipe")?;
    let (output, write_result) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || -> io::Result<()> {
            let mut stdin = BufWriter::new(stdin);
            for entry in entries {
                stdin.write_all(b"./")?;
                stdin.write_all(entry.name.as_os_str().as_encoded_bytes())?;
                if entry.is_directory {
                    stdin.write_all(b"/")?;
                }
                stdin.write_all(&[0])?;
            }
            stdin.flush()
        });

        let output = child.wait_with_output();
        (output, writer.join())
    });

    let output = output?;
    if !matches!(output.status.code(), Some(0 | 1)) {
        bail!(
            "git check-ignore failed in {} ({}): {}",
            root.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    write_result.map_err(|_| anyhow::anyhow!("Writing paths to Git failed"))??;
    Ok(output.stdout)
}
