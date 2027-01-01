mod timestamps;
mod tracked;

use std::{
    collections::HashSet,
    fs,
    io::{BufWriter, Seek, Write},
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};

use super::{Checkout, Repo, git, git_text, output};
use crate::{
    config::Config,
    filesystem::{self, batch},
};

#[derive(Clone, Copy)]
struct Candidate<'a> {
    name: &'a str,
    blob: &'a str,
    mode: u32,
}

impl Repo {
    /// Creates a linked worktree at `destination` and restores missing caches that
    /// both worktrees list in `copyToNewCheckouts`.
    ///
    /// Pass `branch` to create a branch at `revision`. If you omit both, Git
    /// uses the directory name as the branch name.
    ///
    /// Every client that uses the worktree needs Git 2.98 or later with
    /// `core.useNanosec=true`. Warm assumes that Git and the filesystem
    /// support nanosecond timestamps.
    ///
    /// # Errors
    ///
    /// Returns an error if Git's version or settings are incompatible or if Warm
    /// cannot create the worktree, check out its files or restore its caches.
    /// If an error occurs after Git registers the worktree, Warm leaves the
    /// worktree and branch in place.
    pub fn add_worktree(
        &self,
        destination: &Path,
        branch: Option<&str>,
        revision: Option<&str>,
    ) -> Result<()> {
        let destination = self.cwd.join(destination);
        if let Some(entry) = filesystem::metadata(&destination)? {
            ensure!(
                entry.is_dir() && fs::read_dir(&destination)?.next().is_none(),
                "Worktree path is occupied: {}",
                destination.display()
            );
        }
        let parent = destination
            .parent()
            .context("Missing worktree parent")?
            .canonicalize()?;
        ensure!(
            !parent.starts_with(&self.source),
            "Choose a path outside the source worktree"
        );
        self.require_cloning_to(&parent)?;

        let config = Config::load(self)?;
        let checked_out = self.register_worktree(&destination, branch, revision)?;

        // Git can load different settings for the new branch.
        timestamps::check_settings(&destination)
            .with_context(|| format!("Checking Git settings in {}", destination.display()))?;
        if !checked_out {
            populate(&self.source, &destination)
                .with_context(|| format!("Populating new worktree at {}", destination.display()))?;
        }

        config
            .restore_editing(self, &destination)
            .with_context(|| {
                format!(
                    "Restoring caches in new worktree at {}",
                    destination.display()
                )
            })?;
        Ok(())
    }

    fn register_worktree(
        &self,
        destination: &Path,
        branch: Option<&str>,
        revision: Option<&str>,
    ) -> Result<bool> {
        let ((), checkout_on_add) = batch::try_join(
            || timestamps::check_source(&self.source),
            || self.needs_native_checkout(),
        )?;
        let mut add = git(&self.source)?;
        add.args(["worktree", "add"]);
        if !checkout_on_add {
            add.arg("--no-checkout");
        }
        if let Some(name) = branch {
            add.args(["-b", name]);
        }
        let status = add
            .arg("--")
            .arg(destination)
            .args(revision)
            .status()
            .context("Starting git worktree add")?;
        ensure!(status.success(), "git worktree add failed with {status}");

        Ok(checkout_on_add)
    }

    fn needs_native_checkout(&self) -> Result<bool> {
        if self.head.is_none() {
            return Ok(true);
        }
        let sparse = || {
            git_text(
                &self.source,
                ["config", "--bool", "--default=false", "core.sparseCheckout"],
            )
        };
        let (hook, sparse) = batch::try_join(|| has_hook(&self.source, "post-checkout"), sparse)?;
        Ok(hook || sparse.trim() == "true")
    }
}

fn has_hook(worktree: &Path, name: &str) -> Result<bool> {
    let result = git(worktree)?.args(["hook", "list", "-z", name]).output()?;
    match result.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!(
            "Checking for Git hook {name}: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        ),
    }
}

fn populate(source: &Path, destination: &Path) -> Result<()> {
    let (single_write, rewrite_contents) = batch::try_join(
        || needs_single_index_write(destination),
        || needs_git_for_file_contents(destination),
    )?;
    if single_write || rewrite_contents {
        git_text(destination, ["read-tree", "-m", "-u", "HEAD"])?;
        return Ok(());
    }

    git_text(destination, ["read-tree", "HEAD"])?;
    if clone_matching_files(source, destination)? {
        refresh_index(destination)?;
    }
    git_text(destination, ["checkout-index", "--all", "--index"])?;
    Ok(())
}

fn needs_single_index_write(destination: &Path) -> Result<bool> {
    // Git can't list a tracked hook until it checks out the file.
    let hook_path = || {
        output(git(destination)?.args([
            "rev-parse",
            "--path-format=relative",
            "--git-path",
            "hooks/post-index-change",
        ]))
    };
    let (active, path) = batch::try_join(|| has_hook(destination, "post-index-change"), hook_path)?;
    let in_worktree = !path.starts_with(b"../");
    Ok(active || in_worktree)
}

fn needs_git_for_file_contents(destination: &Path) -> Result<bool> {
    let autocrlf = || {
        git_text(
            destination,
            ["config", "get", "--default=false", "core.autocrlf"],
        )
    };
    // The index keeps the original blob ID even when Git checks out a replacement.
    let replacements = || {
        output(git(destination)?.args([
            "for-each-ref",
            "--count=1",
            "--format=%(refname)",
            "refs/replace/",
        ]))
    };
    let (autocrlf, replacements) = batch::try_join(autocrlf, replacements)?;
    Ok(!autocrlf.trim().eq_ignore_ascii_case("false") || !replacements.is_empty())
}

fn clone_matching_files(source: &Path, destination: &Path) -> Result<bool> {
    let index = |root| output(git(root)?.args(["ls-files", "--stage", "-z"]));
    let (entries, target) = batch::try_join(|| index(source), || index(destination))?;
    let tracked: HashSet<_> = entries.split(|&b| b == 0).collect();
    let mut candidates = Vec::new();
    for entry in target.split(|&b| b == 0) {
        if entry.is_empty() || !tracked.contains(entry) {
            continue;
        }
        let Ok(entry) = str::from_utf8(entry) else {
            continue;
        };
        let (header, name) = entry.split_once('\t').context("Invalid Git index entry")?;
        if Path::new(name).ends_with(".gitattributes") {
            continue;
        }
        let mut fields = header.split(' ');
        let mode = match fields.next() {
            Some("100644") => 0o666,
            Some("100755") => 0o777,
            _ => continue,
        };
        let blob = fields.next().context("Missing Git object ID")?;
        candidates.push(Candidate { name, blob, mode });
    }
    if candidates.is_empty() {
        return Ok(false);
    }
    exclude_transformed_files(destination, &mut candidates)?;
    if candidates.is_empty() {
        return Ok(false);
    }
    let checkout = Checkout::discover(destination)?;
    tracked::clone_files(source, &checkout, &candidates)
}

fn exclude_transformed_files(
    destination: &Path,
    candidates: &mut Vec<Candidate<'_>>,
) -> Result<()> {
    let paths = path_list(|writer| {
        for file in candidates.iter() {
            write!(writer, "{}\0", file.name)?;
        }
        Ok(())
    })?;
    let attributes = output(
        git(destination)?
            .args(["check-attr", "--cached", "--all", "-z", "--stdin"])
            .stdin(paths),
    )?;
    let transformed: HashSet<_> = attributes.split(|&b| b == 0).step_by(3).collect();
    candidates.retain(|file| !transformed.contains(file.name.as_bytes()));
    Ok(())
}

fn refresh_index(destination: &Path) -> Result<()> {
    let refresh = git(destination)?
        .args(["update-index", "--ignore-missing", "--really-refresh"])
        .output()
        .context("Refreshing the new worktree index")?;
    if refresh.status.success() {
        return Ok(());
    }

    // Git prints "needs update" on stdout.
    let detail = [&refresh.stderr, &refresh.stdout]
        .map(|stream| String::from_utf8_lossy(stream))
        .join("\n");
    let message = format!(
        "git update-index failed with {}\n{}",
        refresh.status,
        detail.trim()
    );
    bail!("{}", message.trim_end())
}

fn path_list(write_paths: impl FnOnce(&mut BufWriter<fs::File>) -> Result<()>) -> Result<fs::File> {
    let mut writer = BufWriter::new(tempfile::tempfile()?);
    write_paths(&mut writer)?;
    writer.rewind()?;
    Ok(writer.into_inner()?)
}
