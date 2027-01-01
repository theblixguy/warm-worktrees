mod add;
mod commit_id;
pub(crate) mod path;
pub mod review;
pub(crate) mod source_files;
pub(crate) mod worktrees;

pub(crate) use commit_id::CommitId;
pub use path::relative_path;

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

/// The selected source worktree and the state and checkout pool shared with its sibling worktrees.
#[derive(Debug)]
pub struct Repo {
    pub(crate) profiles: &'static crate::config::Profiles,
    /// The root of the worktree whose inputs Warm will build.
    pub(crate) source: PathBuf,
    /// The selected working directory, which can be a subdirectory of the source worktree.
    pub(crate) cwd: PathBuf,
    /// The Git directory shared by all worktrees in the repository.
    pub(crate) common: PathBuf,
    /// The source worktree's Git directory, which owns its index.
    pub(crate) admin: PathBuf,
    pub(crate) state: PathBuf,
    pub(crate) pool: PathBuf,
    pub(crate) head: Option<CommitId>,
    /// The sibling worktree from which the user selected this source, when known.
    pub(crate) invoking_worktree: Option<PathBuf>,
}

/// The worktree and Git directories for one checkout, with its current commit if it has one.
#[derive(Debug)]
pub(crate) struct Checkout {
    source: PathBuf,
    /// The Git directory shared by all worktrees in this repository.
    pub(crate) common: PathBuf,
    /// The Git directory that holds this checkout's index and `HEAD`.
    pub(crate) admin: PathBuf,
    /// The commit at `HEAD`, if the checkout has one.
    pub(crate) head: Option<CommitId>,
    head_reference: Option<HeadReference>,
}

#[derive(Debug)]
enum HeadReference {
    Branch(String),
    Detached,
}

impl Repo {
    /// Discovers the repository containing the directory and creates Warm's state directory.
    ///
    /// # Errors
    ///
    /// Returns an error if Git cannot identify the worktree or the required paths cannot be
    /// accessed.
    pub fn open(profiles: &'static crate::config::Profiles, directory: &Path) -> Result<Self> {
        profiles.validate_registration()?;
        let cwd = directory
            .canonicalize()
            .with_context(|| format!("opening {}", directory.display()))?;

        let Checkout {
            source,
            common,
            admin,
            head,
            ..
        } = Checkout::discover(&cwd)?;

        let caller = env::current_dir()?.canonicalize()?;
        let mut invoking_worktree = None;
        let main = if caller == cwd && common.file_name().is_some_and(|n| n == ".git") {
            common
                .parent()
                .context("missing primary worktree")?
                .to_owned()
        } else {
            let worktree_paths = worktrees::roots(&source)?;

            if caller != cwd
                && worktree_paths
                    .iter()
                    .any(|t| t != &source && caller.starts_with(t))
                && let Ok(r) = output(git(&caller)?.args(["rev-parse", "--show-toplevel"]))
            {
                let p = PathBuf::from(OsString::from_vec(r.trim_suffix(b"\n").to_vec()));
                if worktree_paths.contains(&p) && p != source {
                    invoking_worktree = Some(p);
                }
            }

            worktree_paths
                .into_iter()
                .next()
                .context("Git did not report a primary worktree")?
        };

        let mut name = main
            .file_name()
            .context("missing repository name")?
            .to_owned();
        name.push("-");
        name.push(pool_path_id(&common));

        let pool = main
            .parent()
            .context("missing repository parent")?
            .join(".warm")
            .join(name);

        let state = common.join("warm");
        crate::filesystem::create_private_dir(&state)?;

        Ok(Self {
            profiles,
            source,
            cwd,
            common,
            admin,
            state,
            pool,
            head,
            invoking_worktree,
        })
    }

    /// Checks whether this worktree can supply copy-on-write clones to the destination.
    ///
    /// # Errors
    ///
    /// Returns an error if the filesystem refuses the clone or the probe cannot be created.
    pub(crate) fn require_cloning_to(&self, destination: &Path) -> Result<()> {
        let git_entry = self.source.join(".git");
        let source = if git_entry.is_file() {
            git_entry
        } else {
            self.admin.join("HEAD")
        };
        let probe = tempfile::tempdir_in(destination)?;
        crate::filesystem::cloning::clone_entry(&source, &probe.path().join("probe")).with_context(
            || {
                format!(
                    "Checking copy-on-write support between {} and {}",
                    self.source.display(),
                    destination.display()
                )
            },
        )
    }

    /// Refreshes the recorded commit and returns the current branch when `HEAD` is attached.
    ///
    /// # Errors
    ///
    /// Returns an error if Git discovery fails or the worktree registration has changed.
    pub(crate) fn refresh_revision(&mut self) -> Result<Option<String>> {
        let current = Checkout::discover(&self.cwd)?;
        ensure!(
            current.source == self.source
                && current.common == self.common
                && current.admin == self.admin,
            "The queued worktree now belongs to a different checkout: {}",
            self.cwd.display()
        );

        let branch = current.branch_name()?;
        self.head = current.head;
        Ok(branch)
    }
}

impl Checkout {
    /// Reads a checkout's worktree, Git directories and current commit.
    ///
    /// # Errors
    ///
    /// Returns an error if Git cannot identify the checkout or a reported directory is inaccessible.
    pub(crate) fn discover(cwd: &Path) -> Result<Self> {
        let raw = output(git(cwd)?.args([
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
            "--absolute-git-dir",
            "--revs-only",
            "HEAD^{commit}",
            "--symbolic-full-name",
            "HEAD",
        ]))?;
        let fields: Vec<_> = raw.trim_suffix(b"\n").split(|b| *b == b'\n').collect();
        let (paths_and_head, head_reference) = match fields.split_last() {
            Some((reference, rest)) if let Some(reference) = HeadReference::from_git(reference) => {
                (rest, Some(reference))
            }
            _ => (fields.as_slice(), None),
        };
        let (source, common, admin, head) = match *paths_and_head {
            [source, common, admin, head]
                if let Some(id) = str::from_utf8(head).ok().and_then(|id| id.parse().ok()) =>
            {
                (source, common, admin, Some(id))
            }
            [source, common, admin] => (source, common, admin, None),
            _ => return Self::discover_separately(cwd),
        };
        Ok(Self {
            source: path(source)?,
            common: path(common)?,
            admin: path(admin)?,
            head,
            head_reference,
        })
    }

    fn branch_name(&self) -> Result<Option<String>> {
        if let Some(reference) = &self.head_reference {
            return Ok(reference.branch_name().map(str::to_owned));
        }
        let raw = output(git(&self.source)?.args(["branch", "--show-current"]))?;
        Ok(String::from_utf8(raw)?.lines().next().map(str::to_owned))
    }

    fn discover_separately(cwd: &Path) -> Result<Self> {
        let directory = |flag| -> Result<PathBuf> {
            let raw = output(git(cwd)?.args(["rev-parse", "--path-format=absolute", flag]))?;
            path(raw.trim_suffix(b"\n"))
        };
        let head = output(git(cwd)?.args(["rev-parse", "--revs-only", "HEAD^{commit}"]))?;
        Ok(Self {
            source: directory("--show-toplevel")?,
            common: directory("--git-common-dir")?,
            admin: directory("--absolute-git-dir")?,
            head: String::from_utf8(head)?
                .split_whitespace()
                .next()
                .map(str::parse)
                .transpose()?,
            head_reference: None,
        })
    }
}

impl HeadReference {
    fn branch_name(&self) -> Option<&str> {
        match self {
            Self::Branch(name) => Some(name),
            Self::Detached => None,
        }
    }

    fn from_git(reference: &[u8]) -> Option<Self> {
        if reference == b"HEAD" {
            return Some(Self::Detached);
        }
        let branch = str::from_utf8(reference.strip_prefix(b"refs/heads/")?).ok()?;
        Some(Self::Branch(branch.to_owned()))
    }
}

/// Returns the suffix Warm derives from a repository path when naming its checkout pool.
pub(crate) fn pool_path_id(path: &Path) -> String {
    let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
    hex::encode(&digest[..6])
}

/// Builds a Git command that treats paths literally and uses the requested worktree.
///
/// # Errors
///
/// Returns an error if Git cannot identify its repository-local environment variables.
pub(crate) fn git(cwd: &Path) -> Result<Command> {
    let mut cmd = Command::new("git");
    clear_repository_git_env(&mut cmd)?;
    cmd.arg("--literal-pathspecs").arg("-C").arg(cwd);
    Ok(cmd)
}

/// Runs Git against the selected worktree and returns its UTF-8 output.
///
/// # Errors
///
/// Returns an error if Git fails or emits invalid UTF-8.
pub(crate) fn git_text(
    cwd: &Path,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> Result<String> {
    Ok(String::from_utf8(output(git(cwd)?.args(args))?)?)
}

/// Resolves a Git path query in the given worktree using absolute path output.
///
/// # Errors
///
/// Returns an error if Git cannot resolve the query or emits invalid UTF-8.
pub(crate) fn git_path(path: &Path, flag: &str) -> Result<PathBuf> {
    let text = git_text(path, ["rev-parse", "--path-format=absolute", flag])?;
    Ok(text.trim_suffix('\n').into())
}

/// Removes inherited variables that could direct the child to a different Git repository.
///
/// # Errors
///
/// Returns an error if Git cannot list its repository-local variables.
pub fn clear_repository_git_env(cmd: &mut Command) -> Result<()> {
    for key in local_git_variables()? {
        cmd.env_remove(key);
    }
    Ok(())
}

fn local_git_variables() -> Result<&'static [String]> {
    static NAMES: OnceLock<Vec<String>> = OnceLock::new();
    if let Some(names) = NAMES.get() {
        return Ok(names);
    }

    let names = if env::vars_os().any(|(key, _)| key.as_encoded_bytes().starts_with(b"GIT_")) {
        let output = output(Command::new("git").args(["rev-parse", "--local-env-vars"]))
            .context("listing repository-local Git environment variables")?;
        String::from_utf8(output)?
            .lines()
            .map(str::to_owned)
            .collect()
    } else {
        Vec::new()
    };
    Ok(NAMES.get_or_init(|| names))
}

/// Runs the command and returns the bytes from its standard output.
///
/// # Errors
///
/// Returns an error if the process cannot start or exits unsuccessfully, with its standard error
/// when available.
pub(crate) fn output(cmd: &mut Command) -> Result<Vec<u8>> {
    let out = cmd
        .output()
        .with_context(|| format!("starting {}", cmd.get_program().to_string_lossy()))?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim_end()
    );

    Ok(out.stdout)
}

fn path(bytes: &[u8]) -> Result<PathBuf> {
    Ok(PathBuf::from(OsString::from_vec(bytes.to_vec())).canonicalize()?)
}
