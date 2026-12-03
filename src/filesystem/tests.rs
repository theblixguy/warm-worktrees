use super::cloning::{clone_entry, clone_tree, copy_directory_metadata};
use super::{metadata, read_json, remove, write_json};
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;
#[cfg(target_os = "linux")]
use std::process::Command;

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Record {
    checkout: u32,
}

#[test]
fn state_reads_distinguish_missing_invalid_and_valid_records() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("state.json");
    assert_eq!(read_json::<Record>(&path).unwrap(), None);
    for invalid in ["{", r#"{"checkout":"one"}"#] {
        fs::write(&path, invalid).unwrap();
        let error = read_json::<Record>(&path).unwrap_err();
        assert!(error.to_string().contains(path.to_str().unwrap()));
        assert!(error.source().is_some());
    }

    write_json(&path, &Record { checkout: 1 }).unwrap();
    assert_eq!(read_json(&path).unwrap(), Some(Record { checkout: 1 }));
}

#[test]
fn configuration_accepts_json5_while_state_requires_json() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("record");
    let data = "{checkout:3,}";
    fs::write(&path, data).unwrap();
    assert_eq!(
        json5::from_str::<Record>(data).unwrap(),
        Record { checkout: 3 }
    );
    assert!(read_json::<Record>(&path).is_err());
}

#[test]
fn failed_state_replacement_keeps_destination_and_removes_temporary_file() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("existing");
    fs::create_dir(&path).unwrap();
    fs::write(path.join("keep"), "existing contents").unwrap();
    assert!(write_json(&path, &Record { checkout: 2 }).is_err());
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    assert_eq!(
        fs::read_to_string(path.join("keep")).unwrap(),
        "existing contents"
    );
}

#[test]
fn cloning_across_volumes_reports_both_paths_and_leaves_no_copy() {
    let temp = tempfile::tempdir().unwrap();
    let source = Path::new("/bin/echo");
    if fs::metadata(source).unwrap().dev() == fs::metadata(temp.path()).unwrap().dev() {
        return;
    }

    let destination = temp.path().join("output");
    let message = clone_entry(source, &destination).unwrap_err().to_string();
    assert!(message.contains("/bin/echo"), "{message}");
    assert!(message.contains(destination.to_str().unwrap()), "{message}");
    assert!(message.contains("same volume"), "{message}");
    assert!(!destination.try_exists().unwrap());
}

#[test]
fn updating_directory_metadata_preserves_existing_children() {
    let temp = tempfile::tempdir().unwrap();
    let src = temp.path().join("source");
    let dest = temp.path().join("destination");

    fs::create_dir(&src).unwrap();
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("child"), "keep").unwrap();
    fs::set_permissions(&src, fs::Permissions::from_mode(0o751)).unwrap();
    xattr::set(&src, "user.warm.new", b"value").unwrap();
    xattr::set(&dest, "user.warm.old", b"old").unwrap();

    copy_directory_metadata(&src, &dest).unwrap();
    let original = fs::metadata(&src).unwrap();
    let actual = fs::metadata(&dest).unwrap();

    assert_eq!(
        (actual.mode(), actual.modified().unwrap()),
        (original.mode(), original.modified().unwrap())
    );
    assert_eq!(fs::read(dest.join("child")).unwrap(), b"keep");

    assert_eq!(
        xattr::get(&dest, "user.warm.new").unwrap().as_deref(),
        Some(b"value".as_slice())
    );
    assert!(xattr::get(&dest, "user.warm.old").unwrap().is_none());

    let alias = temp.path().join("alias");
    symlink(&src, &alias).unwrap();

    assert!(copy_directory_metadata(&dest, &alias).is_err());
}

#[test]
fn recursive_copy_installs_child_permissions_before_read_only_parents() {
    let temp = tempfile::tempdir().unwrap();
    let src = temp.path().join("source");
    let dest = temp.path().join("destination");

    fs::create_dir_all(src.join("child")).unwrap();
    fs::write(src.join("child/value"), "keep").unwrap();
    fs::set_permissions(src.join("child"), fs::Permissions::from_mode(0o751)).unwrap();
    fs::set_permissions(&src, fs::Permissions::from_mode(0o555)).unwrap();
    clone_tree(&src, &dest).unwrap();

    assert_eq!(fs::metadata(&dest).unwrap().mode() & 0o777, 0o555);
    assert_eq!(
        fs::metadata(dest.join("child")).unwrap().mode() & 0o777,
        0o751
    );
    assert_eq!(fs::read(dest.join("child/value")).unwrap(), b"keep");

    for dir in [&src, &dest] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

#[test]
fn cleanup_removes_dangling_links_and_preserves_linked_directories() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("product");
    let alias = temp.path().join("alias");

    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("file"), "build").unwrap();
    symlink(&dir, &alias).unwrap();
    remove(&alias).unwrap();

    assert_eq!(fs::read(dir.join("file")).unwrap(), b"build");

    symlink(&dir, &alias).unwrap();
    remove(&dir).unwrap();
    remove(&alias).unwrap();
    remove(&alias).unwrap();

    assert!(metadata(&alias).unwrap().is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn copying_directory_metadata_replaces_inherited_linux_acls() {
    let temp = tempfile::tempdir().unwrap();
    let from = temp.path().join("source");
    let to = temp.path().join("destination");
    fs::create_dir(&from).unwrap();
    fs::create_dir(&to).unwrap();
    for (directory, acl) in [(&from, "u:65534:r-x"), (&to, "d:u:65534:rwx")] {
        assert!(
            Command::new("setfacl")
                .args(["-m", acl])
                .arg(directory)
                .status()
                .unwrap()
                .success()
        );
    }
    copy_directory_metadata(&from, &to).unwrap();
    let output = Command::new("getfacl")
        .args(["-cn"])
        .arg(&to)
        .output()
        .unwrap();
    assert!(output.status.success());
    let acl = String::from_utf8(output.stdout).unwrap();
    assert!(acl.lines().any(|line| line == "user:65534:r-x"), "{acl}");
    assert!(!acl.contains("default:"), "{acl}");
}
