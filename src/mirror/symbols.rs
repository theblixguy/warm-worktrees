use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use serde_json::json;
use uuid::Uuid;

use super::files::run;
use crate::filesystem;
use crate::repo::path::{resolve, validated};

/// Returns the enclosing product and its dSYM path for a requested binary.
///
/// # Errors
///
/// Returns an error for an invalid repository-relative binary path.
pub(super) fn paths(binary: &Path) -> Result<(PathBuf, PathBuf)> {
    validated(binary)?;
    let mut outer = PathBuf::new();

    for part in binary {
        outer.push(part);
        if matches!(
            outer.extension().and_then(|s| s.to_str()),
            Some("app" | "appex" | "framework" | "xctest")
        ) {
            break;
        }
    }

    let mut dsym = outer.as_os_str().to_owned();
    dsym.push(".dSYM");

    Ok((outer, dsym.into()))
}

/// Creates the requested dSYM bundles in the checkout with source mappings for debugging.
///
/// # Errors
///
/// Returns an error if a binary cannot be resolved or the symbol tools fail.
pub(super) fn generate(checkout: &Path, source: &Path, binaries: &[PathBuf]) -> Result<()> {
    let mut groups = BTreeMap::<PathBuf, Vec<PathBuf>>::new();
    for binary in binaries {
        groups
            .entry(paths(binary)?.1)
            .or_default()
            .push(resolve(checkout, binary)?);
    }

    for (name, binaries) in groups {
        let destination = resolve(checkout, &name)?;
        let dir = tempfile::TempDir::with_prefix_in(
            ".warm-symbols-",
            destination
                .parent()
                .context("dSYM has no parent directory")?,
        )?;
        let out = dir
            .path()
            .join(name.file_name().context("dSYM has no name")?);

        run(Command::new("xcrun")
            .arg("dsymutil")
            .args(binaries)
            .arg("-o")
            .arg(&out))?;

        let sections = run(Command::new("xcrun")
            .args(["dwarfdump", "--show-section-sizes"])
            .arg(&out))?;
        ensure!(
            sections.lines().any(nonempty_debug_section),
            "No debug information for {}. Compile with debug information enabled.",
            name.display()
        );

        let output = run(Command::new("xcrun")
            .args(["dwarfdump", "--uuid"])
            .arg(&out))?;
        let mapping = json!({
            "DBGVersion": "3",
            "DBGSourcePathRemapping": source_mapping(checkout, source)
        });
        let mut count = 0;

        for line in output.lines().filter_map(|l| l.strip_prefix("UUID:")) {
            let id = line
                .split_whitespace()
                .next()
                .context("Missing debug UUID")?;
            ensure!(
                id.len() == 36 && Uuid::parse_str(id).is_ok(),
                "Invalid debug UUID in {}",
                name.display()
            );

            let path = out.join("Contents/Resources").join(format!("{id}.plist"));
            let mut plutil = Command::new("/usr/bin/plutil")
                .args(["-convert", "xml1", "-o"])
                .arg(&path)
                .arg("-")
                .stdin(Stdio::piped())
                .spawn()?;
            plutil
                .stdin
                .take()
                .context("No input pipe for plutil")?
                .write_all(&serde_json::to_vec(&mapping)?)?;
            ensure!(
                plutil.wait()?.success(),
                "Failed to write {}",
                path.display()
            );

            count += 1;
        }
        ensure!(count > 0, "No debug UUID found in {}", name.display());
        filesystem::remove(&destination)?;
        fs::rename(out, destination)?;
    }

    Ok(())
}

fn nonempty_debug_section(line: &str) -> bool {
    let mut fields = line.split_whitespace();
    fields.next() == Some("__debug_info")
        && fields
            .next()
            .and_then(|size| size.parse::<u64>().ok())
            .is_some_and(|bytes| bytes > 0)
}

fn source_mapping(checkout: &Path, source: &Path) -> BTreeMap<String, String> {
    let checkout = checkout.to_string_lossy();
    let mut mapping = BTreeMap::from([(checkout.to_string(), source.display().to_string())]);

    if (checkout.starts_with("/private/var/") || checkout.starts_with("/private/tmp/"))
        && let Some(alias) = checkout.strip_prefix("/private")
    {
        mapping.insert(alias.into(), source.display().to_string());
    }

    mapping
}
