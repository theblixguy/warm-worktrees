use std::fs::{self, File, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use tempfile::Builder;

use super::{Candidate, git, output, path_list};
use crate::{
    filesystem::batch,
    mirror::files::rename_exclusive,
    repo::{Checkout, path},
};

const MIN_FILES_PER_TASK: usize = 16;

struct StagedFile<'a> {
    file: Candidate<'a>,
    path: PathBuf,
}

pub(super) fn clone_files(
    source: &Path,
    checkout: &Checkout,
    files: &[Candidate<'_>],
) -> Result<bool> {
    if files.is_empty() {
        return Ok(false);
    }
    let destination = &checkout.source;
    let admin = &checkout.admin;
    if !can_stage_in(admin, destination)? {
        return Ok(false);
    }
    // If checkout stops early, git add -A could pick up unverified files in the worktree.
    let staging = Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(admin)?;
    let device = fs::metadata(staging.path())?.dev();
    let copies = batch::map_with_min_batch_size(files, MIN_FILES_PER_TASK, |&file| {
        stage(source, staging.path(), device, file)
    })?;
    let staged: Vec<_> = copies.into_iter().flatten().collect();
    if staged.is_empty() {
        return Ok(false);
    }

    let verified = verify_clones(admin, staged)?;
    #[cfg(target_os = "macos")]
    let permissions = checkout_permissions(staging.path())?;
    let installed = batch::map_with_min_batch_size(&verified, MIN_FILES_PER_TASK, |copy| {
        let to = path::resolve(destination, Path::new(copy.file.name))?;
        fs::create_dir_all(to.parent().context("Missing file parent")?)?;
        #[cfg(target_os = "macos")]
        fs::set_permissions(
            &copy.path,
            Permissions::from_mode(permissions & copy.file.mode),
        )?;
        install_clone(&copy.path, &to)
    })?;
    staging.close()?;
    Ok(installed.contains(&true))
}

fn can_stage_in(admin: &Path, destination: &Path) -> Result<bool> {
    let from = fs::metadata(admin)?;
    let to = fs::metadata(destination)?;
    if from.dev() != to.dev() {
        return Ok(false);
    }

    // A file moved into the worktree keeps its original group and permissions.
    #[cfg(target_os = "linux")]
    {
        if (from.mode() | to.mode()) & libc::S_ISGID != 0 {
            return Ok(false);
        }
        for dir in [admin, destination] {
            if xattr::list(dir)?.any(|name| name == "system.posix_acl_default") {
                return Ok(false);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        use crate::filesystem::cloning::attributes;

        if from.gid() != to.gid() || attributes::fingerprint(&File::open(destination)?)?.is_some() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn stage<'a>(
    source: &Path,
    staging: &Path,
    device: u64,
    file: Candidate<'a>,
) -> Result<Option<StagedFile<'a>>> {
    let Ok(from) = path::resolve(source, Path::new(file.name)) else {
        return Ok(None);
    };
    let Ok(input) = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(from)
    else {
        return Ok(None);
    };
    let info = input.metadata()?;
    if !info.is_file() || info.dev() != device {
        return Ok(None);
    }

    #[cfg(target_os = "macos")]
    let copy = {
        use crate::filesystem::cloning::attributes;
        use rustix::fs::{CWD, CloneFlags, fclonefileat};

        let copy = Builder::new().make_in(staging, |path| {
            fclonefileat(&input, CWD, path, CloneFlags::NOOWNERCOPY).map_err(std::io::Error::from)
        })?;
        if attributes::fingerprint(&File::open(copy.path())?)?.is_some() {
            return Ok(None);
        }
        copy.into_temp_path()
    };

    #[cfg(target_os = "linux")]
    let copy = {
        let copy = Builder::new()
            .permissions(Permissions::from_mode(file.mode))
            .tempfile_in(staging)?;
        rustix::fs::ioctl_ficlone(copy.as_file(), &input)?;
        copy.as_file().set_modified(info.modified()?)?;
        copy.into_temp_path()
    };
    Ok(Some(StagedFile {
        file,
        path: copy.keep()?,
    }))
}

fn verify_clones<'a>(admin: &Path, staged: Vec<StagedFile<'a>>) -> Result<Vec<StagedFile<'a>>> {
    // Tracked paths can contain newlines, but git hash-object reads one path per line.
    let paths = path_list(|writer| {
        for copy in &staged {
            writeln!(writer, "{}", copy.path.strip_prefix(admin)?.display())?;
        }
        Ok(())
    })?;
    let hashes = String::from_utf8(output(
        git(admin)?
            .arg("--git-dir=.")
            .args(["hash-object", "--no-filters", "--stdin-paths"])
            .stdin(paths),
    )?)?;
    ensure!(
        hashes.lines().count() == staged.len(),
        "Unexpected number of Git object IDs"
    );
    Ok(staged
        .into_iter()
        .zip(hashes.lines())
        .filter_map(|(copy, hash)| (copy.file.blob == hash).then_some(copy))
        .collect())
}

#[cfg(target_os = "macos")]
fn checkout_permissions(staging: &Path) -> Result<u32> {
    // clonefile ignores the umask, which all threads share.
    let template = Builder::new()
        .permissions(Permissions::from_mode(0o777))
        .tempfile_in(staging)?;
    Ok(template.as_file().metadata()?.permissions().mode() & 0o777)
}

fn install_clone(from: &Path, to: &Path) -> Result<bool> {
    let Err(error) = rename_exclusive(from, to) else {
        return Ok(true);
    };
    // Linux can reject a rename across bind mounts even on the same device.
    if error
        .downcast_ref::<io::Error>()
        .is_some_and(|err| err.kind() == io::ErrorKind::CrossesDevices)
    {
        return Ok(false);
    }
    Err(error)
}

#[cfg(target_os = "linux")]
#[test]
fn a_cross_mount_rename_leaves_the_file_for_git() {
    let stage = tempfile::tempdir().unwrap();
    let checkout = tempfile::tempdir_in("/dev/shm").unwrap();
    let from = stage.path().join("clone");
    let to = checkout.path().join("file");
    fs::write(&from, "verified").unwrap();
    assert!(!install_clone(&from, &to).unwrap());
    assert!(!to.try_exists().unwrap());
    let occupied = stage.path().join("occupied");
    fs::write(&occupied, "edit").unwrap();
    assert!(install_clone(&from, &occupied).is_err());
    assert_eq!(fs::read(occupied).unwrap(), b"edit");
}
