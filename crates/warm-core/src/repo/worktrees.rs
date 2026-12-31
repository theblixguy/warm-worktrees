use std::ffi::OsStr;
use std::mem;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::Result;

use super::{CommitId, HeadReference, git, output};

/// A registered worktree and the branch or Git lock that can prevent its reuse.
#[derive(Debug, Default)]
pub(crate) struct GitWorktree {
    pub(crate) path: PathBuf,
    head_reference: Option<HeadReference>,
    pub(crate) head: Option<CommitId>,
    pub(crate) lock: Option<WorktreeLock>,
}

/// Git can lock a worktree with or without a reason.
#[derive(Debug)]
pub(crate) struct WorktreeLock {
    pub(crate) reason: Option<String>,
}

enum Field<'a> {
    Path(&'a Path),
    Branch(&'a [u8]),
    Head(&'a [u8]),
    Detached,
    Locked(&'a [u8]),
    End,
    Other,
}

impl GitWorktree {
    /// Returns the branch name when Git reports an attached branch.
    pub(crate) fn branch_name(&self) -> Option<&str> {
        self.head_reference
            .as_ref()
            .and_then(HeadReference::branch_name)
    }

    /// Checks whether Git reports a detached HEAD for this worktree.
    pub(crate) fn is_detached(&self) -> bool {
        matches!(self.head_reference, Some(HeadReference::Detached))
    }
}

impl<'a> Field<'a> {
    fn parse(field: &'a [u8]) -> Self {
        match field {
            b"" => Self::End,
            b"detached" => Self::Detached,
            b"locked" => Self::Locked(b""),
            _ if let Some(path) = field.strip_prefix(b"worktree ") => {
                Self::Path(Path::new(OsStr::from_bytes(path)))
            }
            _ if let Some(name) = field.strip_prefix(b"branch refs/heads/") => Self::Branch(name),
            _ if let Some(id) = field.strip_prefix(b"HEAD ") => Self::Head(id),
            _ if let Some(reason) = field.strip_prefix(b"locked ") => Self::Locked(reason),
            _ => Self::Other,
        }
    }
}

/// Lists the registered worktrees with their revisions, branches and lock reasons.
///
/// # Errors
///
/// Returns an error if Git cannot list the worktrees or reports an invalid revision or text field.
pub(crate) fn list_worktrees(source: &Path) -> Result<Vec<GitWorktree>> {
    let raw = listing(source)?;
    let mut worktrees = Vec::new();
    let mut current = GitWorktree::default();
    for field in fields(&raw).chain(std::iter::once(Field::End)) {
        match field {
            Field::Path(path) => path.clone_into(&mut current.path),
            Field::Branch(name) => {
                current.head_reference =
                    Some(HeadReference::Branch(str::from_utf8(name)?.to_owned()));
            }
            Field::Head(id) => current.head = Some(str::from_utf8(id)?.parse()?),
            Field::Locked(reason) => {
                let reason = str::from_utf8(reason)?;
                current.lock = Some(WorktreeLock {
                    reason: (!reason.is_empty()).then(|| reason.to_owned()),
                });
            }
            Field::Detached => current.head_reference = Some(HeadReference::Detached),
            Field::End if !current.path.is_empty() => worktrees.push(mem::take(&mut current)),
            Field::End | Field::Other => (),
        }
    }
    Ok(worktrees)
}

/// Lists the registered worktree roots in Git's order, with the primary worktree first.
///
/// # Errors
///
/// Returns an error if Git cannot list the worktrees.
pub(crate) fn roots(source: &Path) -> Result<Vec<PathBuf>> {
    let raw = listing(source)?;
    Ok(fields(&raw)
        .filter_map(|field| match field {
            Field::Path(path) => Some(path.to_owned()),
            _ => None,
        })
        .collect())
}

fn fields(raw: &[u8]) -> impl Iterator<Item = Field<'_>> {
    raw.split(|&byte| byte == 0).map(Field::parse)
}

fn listing(source: &Path) -> Result<Vec<u8>> {
    output(git(source)?.args(["worktree", "list", "--porcelain", "-z"]))
}
