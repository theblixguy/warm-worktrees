use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use super::metadata::file_key;
use super::staging::Staging;
use super::transaction::{Product, Purpose, publish};
use super::version;
use crate::filesystem::cloning::attributes;
use crate::repo::Repo;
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

        let digest = journal_digest(&path, Sha256::new().chain_update(bytes));
        let expected = format!("file:{mode}:{digest}");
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
fn large_directory_versions_match_the_recovery_journal_format() {
    let temp = tempfile::tempdir().unwrap();
    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    // The last two names sort in opposite orders in UTF-8 and UTF-16.
    let names = (0..1600)
        .map(|n| format!("{n:04}"))
        .chain(["\u{10000}", "\u{e000}"].map(String::from));
    for name in names.clone().rev() {
        fs::write(temp.path().join(&name), name).unwrap();
    }

    let mut entries = Sha256::new();
    for name in names {
        let child = version(&temp.path().join(&name)).unwrap();
        entries.update(format!(r#"["{name}","{child}"]"#));
    }
    let digest = journal_digest(temp.path(), entries);
    assert_eq!(
        version(temp.path()).unwrap().to_string(),
        format!("directory:448:{digest}")
    );
}

fn journal_digest(path: &Path, contents: Sha256) -> String {
    let digest = contents.finalize();
    let file = fs::File::open(path).unwrap();
    let Some(attributes) = attributes::fingerprint(&file).unwrap() else {
        return hex::encode(digest);
    };
    let mut expected = Sha256::new();
    expected.update(b"warm-content-and-attributes");
    expected.update(digest);
    expected.update(attributes);
    hex::encode(expected.finalize())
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
    let (_temp, repo, checkout) = export_project();
    let destination = repo.source.join("product");
    fs::write(&destination, b"previous").unwrap();

    let from = checkout.join("product");
    fs::write(&from, b"finished").unwrap();

    let product = Product {
        name: RepositoryPath::try_from(PathBuf::from("product")).unwrap(),
        before: version(&destination).unwrap(),
        after: version(&from).unwrap(),
    };

    fs::write(&from, b"edited by a background process").unwrap();

    assert_publication_rejected(&repo, &checkout, product, &Staging::default());
    assert_eq!(fs::read(destination).unwrap(), b"previous");
}

#[test]
fn a_corrupt_clone_cannot_supply_its_own_expected_version() {
    use crate::filesystem::cloning::clone_tree;

    let (_temp, repo, checkout) = export_project();
    let name = PathBuf::from("product");
    let destination = repo.source.join(&name);
    let from = checkout.join(&name);
    fs::create_dir(&destination).unwrap();
    fs::write(destination.join("file"), "previous").unwrap();
    fs::create_dir(&from).unwrap();
    fs::write(from.join("file"), "new").unwrap();

    let outputs = super::capture_outputs(&repo, &[name]).unwrap();
    let staging = Staging::prepare(&repo, &checkout, &outputs, |source, copy| {
        clone_tree(source, copy)?;
        fs::write(copy.join("file"), "bad")?;
        Ok(())
    })
    .unwrap();
    let output = &outputs[0];
    let after = staging
        .replacement(output, &checkout, &destination)
        .unwrap()
        .unwrap();
    let product = Product {
        name: output.name.clone(),
        before: output.before.clone(),
        after,
    };
    assert_publication_rejected(&repo, &checkout, product, &staging);
    assert_eq!(fs::read(destination.join("file")).unwrap(), b"previous");
}

fn export_project() -> (tempfile::TempDir, Repo, PathBuf) {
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

    let repo = Repo::open(&EMPTY, &source).unwrap();
    (temp, repo, checkout)
}

fn assert_publication_rejected(repo: &Repo, checkout: &Path, product: Product, staging: &Staging) {
    let error = publish(
        repo,
        checkout,
        repo.head.as_ref().unwrap(),
        Purpose::BuildOutputs,
        vec![product],
        staging,
        &[],
    )
    .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("Build output changed while exporting: product")
    );
    assert!(!repo.state.join("export.json").exists());
}
