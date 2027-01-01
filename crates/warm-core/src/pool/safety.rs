use crate::config::Config;
use crate::repo::path::{comparison_key, first_overlapping_name};
use crate::repo::{CommitId, Repo, git, git_path, git_text, output};
use anyhow::{Result, bail, ensure};
use std::collections::HashSet;
use std::path::Path;

enum UnmanagedFiles {
    Untracked,
    Ignored,
}

struct IndexEntry<'a> {
    name: &'a str,
    visibility: Visibility,
    submodule: bool,
}

#[derive(PartialEq, Eq)]
enum Visibility {
    Normal,
    AssumeUnchanged,
    SkipWorktree,
}

impl<'a> IndexEntry<'a> {
    fn parse(record: &'a str) -> Option<Self> {
        let (header, name) = record.split_once('\t')?;
        let (tag, stage) = header.split_once(' ')?;
        let visibility = match tag.as_bytes() {
            b"S" | b"s" => Visibility::SkipWorktree,
            [flag] if flag.is_ascii_lowercase() => Visibility::AssumeUnchanged,
            _ => Visibility::Normal,
        };
        Some(Self {
            name,
            visibility,
            submodule: stage.starts_with("160000 "),
        })
    }
}

impl UnmanagedFiles {
    fn listing_flags(&self) -> &'static str {
        match self {
            Self::Untracked => "-oz",
            Self::Ignored => "-oiz",
        }
    }
}

/// Checks that an editing worktree can be released and returns its verified configuration.
///
/// # Errors
///
/// Returns an error for edits, unmanaged files or hidden index state that could be lost on reuse.
pub(super) fn releasable(repo: &Repo, path: &Path) -> Result<Config> {
    let status = git_text(
        path,
        ["status", "--porcelain", "--ignore-submodules=none", "-uno"],
    )?;
    ensure!(
        status.is_empty(),
        "Worktree has tracked changes: {}",
        path.display()
    );

    let admin = git_path(path, "--absolute-git-dir")?;
    for operation in [
        "MERGE_HEAD",
        "rebase-merge",
        "rebase-apply",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "sequencer",
        "BISECT_START",
    ] {
        ensure!(
            !admin.join(operation).try_exists()?,
            "Git operation in progress: {operation}"
        );
    }

    let cfg = Config::load_path(repo.profiles, path)?;
    let keep: Vec<_> = cfg
        .retain
        .iter()
        .chain(&cfg.outputs)
        .chain(&cfg.reset_on_revision_change)
        .collect();

    for files in [UnmanagedFiles::Untracked, UnmanagedFiles::Ignored] {
        for entry in git_text(
            path,
            [
                "ls-files",
                files.listing_flags(),
                "--directory",
                "--no-empty-directory",
                "--exclude-standard",
            ],
        )?
        .split_terminator('\0')
        {
            let name = Path::new(entry.trim_end_matches('/'));
            if keep.iter().any(|k| name.starts_with(k)) {
                continue;
            }

            if keep.iter().any(|k| k.starts_with(name)) {
                let entries = git_text(path, ["ls-files", "-oz", "--", entry])?;
                if !entries.is_empty()
                    && entries
                        .split_terminator('\0')
                        .all(|s| keep.iter().any(|k| Path::new(s).starts_with(k)))
                {
                    continue;
                }
            }

            match files {
                UnmanagedFiles::Untracked => bail!(
                    "Unmanaged file in worktree: {}\n\
                     Commit it or move it out of the checkout before releasing the worktree.",
                    name.display()
                ),
                UnmanagedFiles::Ignored => bail!(
                    "Unmanaged file in worktree: {}\nIf this is a reusable build product, add {} \
                     to retain in warm.json5 and commit the change. Otherwise move it out of the checkout.",
                    name.display(),
                    serde_json::to_string(name)?
                ),
            }
        }
    }

    let listing = git_text(path, ["ls-files", "--stage", "-v", "-z"])?;
    let entries = listing.split_terminator('\0').filter_map(IndexEntry::parse);
    check_hidden(path, entries.clone())?;
    for entry in entries.filter(|entry| entry.submodule) {
        let nested = path.join(entry.name);
        if nested.join(".git").try_exists()? {
            ensure!(
                git_path(&nested, "--show-toplevel")?.canonicalize()? == nested,
                "Invalid submodule: {}",
                nested.display()
            );
            releasable(repo, &nested)?;
        }
    }

    if let Some(name) = tracked_conflict(path, &cfg, None)? {
        bail!("Refusing to treat tracked path {name} as build output");
    }

    Ok(cfg)
}

/// Returns the first tracked path that overlaps a managed output, including paths in an optional
/// target revision.
///
/// # Errors
///
/// Returns an error if Git cannot list the index or the requested revision.
pub(super) fn tracked_conflict(
    path: &Path,
    cfg: &Config,
    additional_revision: Option<&CommitId>,
) -> Result<Option<String>> {
    let protected: Vec<_> = cfg
        .retain
        .iter()
        .chain(&cfg.outputs)
        .chain(&cfg.reset_on_revision_change)
        .map(|path| comparison_key(path))
        .collect();
    if protected.is_empty() {
        return Ok(None);
    }

    let index = git_text(path, ["ls-files", "--with-tree=HEAD", "-z"])?;
    let target = additional_revision
        .map(|revision| git_text(path, ["ls-tree", "-rz", "--name-only", revision.as_str()]))
        .transpose()?;
    let target_paths = target.iter().flat_map(|paths| paths.split_terminator('\0'));

    let names = index.split_terminator('\0').chain(target_paths);
    Ok(first_overlapping_name(names, &protected).map(str::to_owned))
}

fn check_hidden<'a>(path: &Path, entries: impl Iterator<Item = IndexEntry<'a>>) -> Result<()> {
    let mut flagged = HashSet::new();
    let mut sparse = None;

    for entry in entries {
        if entry.visibility == Visibility::Normal {
            continue;
        }
        if entry.visibility == Visibility::SkipWorktree
            && crate::filesystem::metadata(&path.join(entry.name))?.is_none()
        {
            if sparse.is_none() {
                let args = [
                    "config",
                    "--bool",
                    "--default=false",
                    "--get",
                    "core.sparseCheckout",
                ];
                sparse = Some(git_text(path, args)?.trim().parse().unwrap_or_default());
            }

            if sparse == Some(true) {
                continue;
            }
        }

        flagged.insert(entry.name);
    }

    if flagged.is_empty() {
        return Ok(());
    }

    let temp = tempfile::tempdir()?;
    let inspect = |args: &[&str]| -> Result<String> {
        Ok(String::from_utf8(output(
            git(path)?
                .env("GIT_INDEX_FILE", temp.path().join("index"))
                .args([
                    "-c",
                    "core.sparseCheckout=false",
                    "-c",
                    "core.ignoreStat=false",
                    "-c",
                    "core.fsmonitor=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                ])
                .args(args),
        )?)?)
    };
    inspect(&["read-tree", "HEAD"])?;

    let changes = inspect(&[
        "diff",
        "--no-renames",
        "--name-only",
        "-z",
        "--ignore-submodules=none",
        "HEAD",
        "--",
    ])?;

    if let Some(changed) = changes
        .split_terminator('\0')
        .find(|name| flagged.contains(name))
    {
        bail!("Worktree has tracked changes hidden by Git index flags: {changed}");
    }

    Ok(())
}
