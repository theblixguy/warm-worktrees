mod statistics;

pub(super) use statistics::{mean_time, median_bytes};

use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::OsStr,
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

/// Finds the Warm executable for the benchmark, preferring an explicit path over a sibling Cargo
/// build.
///
/// # Errors
///
/// Returns an error if the supplied path cannot be resolved or a local binary cannot be found.
pub(super) fn warm_binary(explicit: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path.canonicalize()?);
    }

    let executable = std::env::current_exe()?;
    let directory = executable.parent().context("Missing benchmark directory")?;
    let sibling = directory.join("warm");

    if sibling.is_file() {
        return Ok(sibling);
    }

    let candidate = directory
        .parent()
        .context("Missing Cargo profile directory")?
        .join("warm");
    ensure!(
        candidate.is_file(),
        "Build warm first or pass --warm <path>."
    );

    Ok(candidate)
}

/// Creates two linked worktrees whose Swift programs print different messages.
///
/// # Errors
///
/// Returns an error if the fixture files or Git worktrees cannot be created.
pub(super) fn sample_checkouts(root: &Path) -> Result<(PathBuf, PathBuf)> {
    let first = root.join("first");
    let second = root.join("second");
    fs::create_dir_all(first.join("Sources"))?;
    fs::write(
        first.join("Package.swift"),
        r#"// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "Sample",
    targets: [.executableTarget(name: "Sample", path: "Sources")]
)
"#,
    )?;
    fs::write(first.join(".gitignore"), ".build/\n")?;
    write_program(&first, "original")?;
    git(&first, &["init", "-qb", "main"])?;
    git(&first, &["add", "."])?;
    git(&first, &["commit", "-qm", "Add sample"])?;
    git(
        &first,
        &[
            "worktree",
            "add",
            "-qb",
            "feature",
            second.to_str().context("invalid worktree path")?,
        ],
    )?;
    write_program(&second, "feature")?;
    git(&second, &["commit", "-qam", "Change feature message"])?;

    Ok((first, second))
}

/// Replaces the sample Swift executable's source with a program that prints the fixture message.
///
/// # Errors
///
/// Returns an error if the source file cannot be written.
pub(super) fn write_program(checkout: &Path, message: &str) -> io::Result<()> {
    fs::write(
        checkout.join("Sources/main.swift"),
        format!("print(\"{message}\")\n"),
    )
}

/// Builds a child command with inherited Git environment variables removed.
pub(super) fn isolated_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    for (name, _) in std::env::vars_os() {
        if name.as_bytes().starts_with(b"GIT_") {
            command.env_remove(name);
        }
    }

    command
}

/// Runs Git in a fixture with a fixed commit identity and commit signing disabled.
///
/// # Errors
///
/// Returns an error if Git cannot start or exits unsuccessfully.
pub(super) fn git(cwd: &Path, args: &[&str]) -> Result<()> {
    let output = isolated_command("git")
        .current_dir(cwd)
        .args([
            "-c",
            "user.name=Warm",
            "-c",
            "user.email=warm@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    Ok(())
}

/// Samples available disk space until consecutive readings agree.
///
/// # Errors
///
/// Returns an error if the volume cannot be measured or free space keeps changing until the
/// timeout.
pub(super) fn settled_free_bytes(path: &Path) -> Result<i128> {
    let start = Instant::now();
    let mut previous = free_bytes(path)?;
    let mut matches = 0;

    while start.elapsed() < Duration::from_secs(15) {
        std::thread::sleep(Duration::from_millis(500));
        let current = free_bytes(path)?;

        if previous == current {
            matches += 1;
            if matches == 3 {
                return Ok(current);
            }
        } else {
            matches = 0;
        }

        previous = current;
    }

    bail!("Free space kept changing. Use a dedicated, idle volume for --disk-volume.")
}

#[cfg(target_os = "macos")]
fn free_bytes(path: &Path) -> Result<i128> {
    let info = rustix::fs::statfs(path)?;
    let device = info.f_mntfromname.map(i8::cast_unsigned);
    let device = std::ffi::CStr::from_bytes_until_nul(&device)?;
    // On a sparse image, statfs can report the host's free space even when the build writes to the image.
    let output = Command::new("/bin/sh")
        .args(["-c", r#"/usr/sbin/diskutil info -plist "$1" | /usr/bin/plutil -extract APFSContainerFree raw -o - -"#, "disk-space"])
        .arg(OsStr::from_bytes(device.to_bytes()))
        .output()?;
    ensure!(
        output.status.success(),
        "Could not read APFS container space for {} on {}",
        path.display(),
        device.display()
    );
    Ok(std::str::from_utf8(&output.stdout)?.trim().parse()?)
}

#[cfg(not(target_os = "macos"))]
fn free_bytes(path: &Path) -> io::Result<i128> {
    let info = rustix::fs::statfs(path)?;
    Ok(i128::from(info.f_bfree) * i128::from(info.f_bsize))
}
