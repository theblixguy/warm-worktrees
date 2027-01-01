use rustix::fs::{AtFlags, CWD, Dir, Mode, OFlags, fstat, openat, readlinkat, statat};
use std::ffi::OsStr;
use std::io::BufWriter;
use std::os::{
    fd::{AsFd, BorrowedFd, OwnedFd},
    unix::ffi::OsStrExt,
};
use std::path::{Path, PathBuf};

use super::version::Version;
use crate::config::paths;
use crate::filesystem::batch;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

const SCAN_BATCH_SIZE: usize = 16;
const MIN_ENTRIES_PER_SCAN: usize = 2;

struct CacheEntry {
    path: PathBuf,
    version: Version,
    children: Vec<(PathBuf, Version)>,
}

impl CacheEntry {
    fn read(parent: BorrowedFd<'_>, name: &Path, path: PathBuf, version: Version) -> Result<Self> {
        let children = if version.is_directory() {
            let mut directory = Dir::new(open_directory(parent, name, &path, version)?)?;
            let names = child_names(&mut directory, &path)?;
            let fd = directory.fd()?;
            let versions = batch::map_with_min_batch_size(&names, MIN_ENTRIES_PER_SCAN, |child| {
                read_version(fd, child)
                    .with_context(|| format!("Inspecting {}", path.join(child).display()))
            })?;
            names.into_iter().zip(versions).collect()
        } else {
            Vec::new()
        };
        Ok(Self {
            path,
            version,
            children,
        })
    }

    fn visit(
        self,
        root: &Path,
        parent: BorrowedFd<'_>,
        name: &Path,
        record: &mut impl FnMut(&Path, Version) -> Result<()>,
    ) -> Result<()> {
        let path = &self.path;
        record(path, self.version)?;
        if matches!(self.version, Version::Symlink(_)) {
            let link = readlinkat(parent, name, Vec::new())?;
            let target = Path::new(OsStr::from_bytes(link.as_bytes()));
            ensure!(
                target.is_relative()
                    && paths::joined(path.parent().context("Missing link parent")?, target)
                        .starts_with(root)
                    && path.canonicalize()?.starts_with(root),
                "Cache contains a link outside its directory: {}",
                path.display()
            );
        }
        if !self.version.is_directory() {
            return Ok(());
        }
        let files_only = self
            .children
            .iter()
            .all(|(_, version)| matches!(version, Version::File(_)));
        if files_only {
            self.check_unchanged(parent, name)?;
            for (child, version) in &self.children {
                record(&path.join(child), *version)?;
            }
        } else {
            // Keep the directory open so a symlink can't redirect the next batch.
            let directory = open_directory(parent, name, path, self.version)?;
            let fd = directory.as_fd();
            for batch in self.children.chunks(SCAN_BATCH_SIZE) {
                let entries = batch::map_with_min_batch_size(
                    batch,
                    MIN_ENTRIES_PER_SCAN,
                    |(child, version)| Self::read(fd, child, path.join(child), *version),
                )?;
                for ((child, _), entry) in batch.iter().zip(entries) {
                    entry.visit(root, fd, child, record)?;
                }
            }
        }
        self.check_unchanged(parent, name)
    }

    fn check_unchanged(&self, parent: BorrowedFd<'_>, name: &Path) -> Result<()> {
        let current = read_version(parent, name)
            .with_context(|| format!("Inspecting {}", self.path.display()))?;
        ensure!(
            self.version == current,
            "Cache changed at {}",
            self.path.display()
        );
        Ok(())
    }
}

pub(super) fn scan_cache(root: &Path, mut record: impl FnMut(&Path, Version)) -> Result<String> {
    let mut hash = BufWriter::new(digest_io::IoWrapper(Sha256::new()));
    let version =
        read_version(CWD, root).with_context(|| format!("Inspecting {}", root.display()))?;
    let entry = CacheEntry::read(CWD, root, root.to_owned(), version)?;
    entry.visit(root, CWD, root, &mut |path, version| {
        let name = path.strip_prefix(root)?;
        serde_json::to_writer(&mut hash, &(name, &version))?;
        record(name, version);
        Ok(())
    })?;
    Ok(hex::encode(hash.into_inner()?.0.finalize()))
}

fn open_directory(
    parent: BorrowedFd<'_>,
    name: &Path,
    path: &Path,
    version: Version,
) -> Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = openat(parent, name, flags, Mode::empty())
        .with_context(|| format!("Opening {}", path.display()))?;
    ensure!(
        version == Version::from_metadata(&fstat(&fd)?)?,
        "Cache changed at {}",
        path.display()
    );
    Ok(fd)
}

fn child_names(directory: &mut Dir, path: &Path) -> Result<Vec<PathBuf>> {
    let mut names = Vec::new();
    for entry in directory {
        let entry = entry?;
        let child = OsStr::from_bytes(entry.file_name().to_bytes());
        if child == "." || child == ".." {
            continue;
        }
        ensure!(
            !child.eq_ignore_ascii_case(".git"),
            "Cache contains Git metadata: {}",
            path.display()
        );
        names.push(PathBuf::from(child));
    }
    names.sort_unstable();
    Ok(names)
}

fn read_version(parent: BorrowedFd<'_>, name: &Path) -> Result<Version> {
    let stat = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    Version::from_metadata(&stat)
}

#[cfg(test)]
mod tests {
    use super::{SCAN_BATCH_SIZE, scan_cache};
    use std::{fs, os::unix::fs::symlink, path::Path};

    #[test]
    fn replacing_a_pending_directory_with_an_external_link_stops_the_scan() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("cache");
        let pending = root.join("pending");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&pending).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(pending.join("file"), "cached").unwrap();
        fs::write(outside.join("file"), "private").unwrap();
        for name in ["a", "b", "c"] {
            fs::write(root.join(name), "").unwrap();
        }

        let result = scan_cache(&root, |name, _| {
            if name == Path::new("a") {
                fs::rename(&pending, temp.path().join("moved")).unwrap();
                symlink(&outside, &pending).unwrap();
            }
            assert_ne!(name, Path::new("pending/file"));
        });
        assert!(result.is_err());
    }

    #[test]
    fn replacing_an_active_directory_cannot_redirect_later_batches() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("cache");
        let active = root.join("active");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&active).unwrap();
        fs::create_dir_all(outside.join("last")).unwrap();
        for i in 0..SCAN_BATCH_SIZE {
            for dir in [&active, &outside] {
                fs::write(dir.join(i.to_string()), "").unwrap();
            }
        }
        fs::write(active.join("last"), "").unwrap();
        fs::write(outside.join("last/private"), "").unwrap();

        let result = scan_cache(&root, |name, _| {
            if name == Path::new("active/0") {
                fs::rename(&active, temp.path().join("moved")).unwrap();
                symlink(&outside, &active).unwrap();
            }
            assert_ne!(name, Path::new("active/last/private"));
        });
        assert!(result.is_err());
    }
}
