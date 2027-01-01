use std::path::Path;

use anyhow::{Result, ensure};

use crate::{filesystem::batch, repo::git_text};

pub(super) fn check_source(source: &Path) -> Result<()> {
    let version = git_text(source, ["--version"])?;
    ensure!(
        git_release(&version).is_some_and(|release| release >= (2, 98)),
        "warm worktree add requires Git 2.98 or later. Found {}",
        version.trim()
    );
    check_settings(source)
}

fn git_release(version: &str) -> Option<(u32, u32)> {
    let mut parts = version
        .strip_prefix("git version ")?
        .split_whitespace()
        .next()?
        .split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

pub(super) fn check_settings(worktree: &Path) -> Result<()> {
    let enabled = |key, default| {
        let value = git_text(
            worktree,
            ["config", "get", "--type=bool", "--default", default, key],
        )?;
        Ok(value.trim() == "true")
    };
    let nanoseconds = || enabled("core.useNanosec", "false");
    let trust_ctime = || enabled("core.trustctime", "true");
    let check_stat = || {
        git_text(
            worktree,
            ["config", "get", "--default=default", "core.checkStat"],
        )
    };
    let (nanos, (trust, stat)) =
        batch::try_join(nanoseconds, || batch::try_join(trust_ctime, check_stat))?;
    ensure!(
        nanos,
        "To use warm worktree add, run 'git config core.useNanosec true' in the repository"
    );
    ensure!(trust, "warm worktree add requires core.trustctime=true");
    ensure!(
        stat.trim().eq_ignore_ascii_case("default"),
        "warm worktree add requires core.checkStat=default"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::git_release;

    #[test]
    fn git_release_reads_the_major_and_minor_numbers_before_vendor_details() {
        assert_eq!(
            git_release("git version 2.54.0 (Apple Git-157)\n"),
            Some((2, 54))
        );
        assert_eq!(git_release("git version 2.100.0\n"), Some((2, 100)));
        assert_eq!(git_release("git version 3.0.GIT\n"), Some((3, 0)));
        assert_eq!(git_release("git version unknown\n"), None);
    }
}
