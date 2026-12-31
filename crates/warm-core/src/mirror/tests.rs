use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use super::metadata::file_key;
use super::version;
use crate::repo::path::{RepositoryPath, resolve};

static EMPTY: crate::config::Profiles = crate::config::Profiles::new("[]", &[]);
#[test]
fn native_file_keys_detect_hard_link_edits_and_exclude_paths_through_symlinks() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("worktree");
    let outside = temp.path().join("outside");

    fs::create_dir_all(source.join("sources")).unwrap();
    fs::create_dir(&outside).unwrap();
    symlink(&outside, source.join("linked")).unwrap();

    let relative = Path::new("sources/line\nbreak");
    let file = resolve(&source, relative).unwrap();
    fs::write(&file, "one").unwrap();
    fs::hard_link(&file, outside.join("alias")).unwrap();
    for path in [
        "linked/alias",
        "../outside/alias",
        "sources/../../outside/alias",
        "/elsewhere",
    ] {
        assert!(resolve(&source, Path::new(path)).is_err());
    }

    let key = file_key(&file).unwrap();
    fs::write(outside.join("alias"), "two").unwrap();

    let next = file_key(&file).unwrap();
    if next.is_some() {
        assert_ne!(key, next);
    }

    assert_eq!(file_key(&source.join("missing")).unwrap(), None);
}

#[test]
fn file_versions_hash_the_complete_file_and_permissions() {
    let temp = tempfile::tempdir().unwrap();
    for n in 0..80_u8 {
        let bytes = vec![n; usize::from(n) * 2048];
        let mode = if n % 2 == 0 { 0o640 } else { 0o750 };
        let path = temp.path().join(n.to_string());
        fs::write(&path, &bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();

        let expected = format!("file:{mode}:{}", hex::encode(Sha256::digest(bytes)));
        assert_eq!(version(&path).unwrap().to_string(), expected);
    }

    let link = temp.path().join("file-link");
    symlink("0", &link).unwrap();

    assert_eq!(version(&link).unwrap().to_string(), "link:0");
}

#[test]
fn a_symlink_target_that_cannot_be_recorded_names_the_link() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let temp = tempfile::tempdir().unwrap();
    let link = temp.path().join("output");
    symlink(OsStr::from_bytes(b"object-\xff"), &link).unwrap();

    let error = version(&link).unwrap_err().to_string();
    assert!(error.contains(link.to_str().unwrap()), "{error}");
}

#[test]
fn directory_versions_observe_links_alongside_regular_files() {
    let temp = tempfile::tempdir().unwrap();
    for n in 0..80 {
        fs::write(temp.path().join(format!("entry-{n}")), n.to_string()).unwrap();
    }

    let link = temp.path().join("alias");
    symlink("entry-0", &link).unwrap();

    let previous = version(temp.path()).unwrap();
    fs::remove_file(&link).unwrap();
    symlink("missing", &link).unwrap();

    assert_ne!(version(temp.path()).unwrap(), previous);
}

#[test]
fn output_changed_before_staging_preserves_previous_publication() {
    use super::staging::Staging;
    use super::transaction::{Product, Purpose, publish};
    use crate::repo::Repo;

    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let checkout = temp.path().join("checkout");

    fs::create_dir(&source).unwrap();
    fs::create_dir(&checkout).unwrap();
    for args in [
        vec!["init", "-q"],
        vec![
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "initial",
            "--allow-empty",
        ],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&source)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }

    let destination = source.join("product");
    fs::write(&destination, b"previous").unwrap();

    let from = checkout.join("product");
    fs::write(&from, b"finished").unwrap();

    let product = Product {
        name: RepositoryPath::try_from(PathBuf::from("product")).unwrap(),
        before: version(&destination).unwrap(),
        after: version(&from).unwrap(),
    };

    fs::write(&from, b"edited by a background process").unwrap();

    let repo = Repo::open(&EMPTY, &source).unwrap();
    let error = publish(
        &repo,
        &checkout,
        repo.head.as_ref().unwrap(),
        Purpose::BuildOutputs,
        vec![product],
        &Staging::default(),
    )
    .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("Build output changed while exporting: product")
    );
    assert_eq!(fs::read(destination).unwrap(), b"previous");
    assert!(!repo.state.join("export.json").exists());
}
