use crate::project::{Project, success};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

#[test]
fn delivery_preserves_modification_times_and_breaks_external_hard_links() {
    let project = Project::new();
    let outputs = ["--output", "products"];
    let checkout = PathBuf::from(success(
        &project.build(&outputs, "mkdir products; printf one > products/file; pwd"),
    ));
    let file = project.root.join("products/file");
    let generated = checkout.join("products/file");
    let modified = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    fs::set_times(&generated, fs::FileTimes::new().set_modified(modified)).unwrap();
    success(&project.build(&outputs, "true"));
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), modified);

    let alias = project.temp.path().join("alias");
    fs::hard_link(&file, &alias).unwrap();
    success(&project.build(&outputs, "true"));
    fs::write(alias, "changed").unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"one");
}

#[test]
fn a_metadata_only_change_to_a_generated_file_is_delivered() {
    let project = Project::new();
    let outputs = ["--output", "products"];
    let checkout = PathBuf::from(success(
        &project.build(&outputs, "mkdir products; printf one > products/file; pwd"),
    ));
    let generated = checkout.join("products/file");
    xattr::set(&generated, "user.warm.test", b"changed").unwrap();
    success(&project.build(&outputs, "true"));
    assert_eq!(
        xattr::get(project.root.join("products/file"), "user.warm.test")
            .unwrap()
            .as_deref(),
        Some(b"changed".as_slice())
    );
}

#[cfg(target_os = "linux")]
#[test]
fn an_unchanged_setgid_directory_keeps_its_group_inheritance() {
    use std::os::unix::fs::MetadataExt;

    let project = Project::new();
    let outputs = ["--output", "products"];
    success(&project.build(
        &outputs,
        "mkdir products; chmod g+s products; mkdir products/sub; printf one > products/sub/file",
    ));
    let sub = project.root.join("products/sub");
    let original = fs::metadata(&sub).unwrap();
    assert_ne!(original.mode() & 0o2000, 0);
    success(&project.build(&outputs, "true"));
    let current = fs::metadata(sub).unwrap();
    assert_eq!(current.ino(), original.ino());
    assert_eq!(current.mode(), original.mode());
}

#[test]
fn directory_and_symlink_products_preserve_metadata() {
    let project = Project::new();
    let source = project.root.join("template");
    fs::write(&source, b"data").unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o751)).unwrap();
    xattr::set(&source, "user.warm.test", b"preserved").unwrap();
    #[cfg(target_os = "macos")]
    let set_acl = ["/bin/chmod", "+a", "everyone allow readattr"];
    #[cfg(target_os = "linux")]
    let set_acl = ["setfacl", "-m", "u:65534:r--,m::r-x"];
    success(
        &Command::new(set_acl[0])
            .args(&set_acl[1..])
            .arg(&source)
            .output()
            .unwrap(),
    );

    success(&project.build(
        &["--output", "products", "--output", "link"],
        "mkdir -p products/a; mv template products/a/tool; ln -s products/a/tool link",
    ));

    let tool = project.root.join("products/a/tool");
    #[cfg(target_os = "macos")]
    let (read_acl, entry): (&[&str], _) = (&["/bin/ls", "-le"], " allow readattr");
    #[cfg(target_os = "linux")]
    let (read_acl, entry): (&[&str], _) = (&["getfacl", "-cn"], "user:65534:r--");
    let acl = success(
        &Command::new(read_acl[0])
            .args(&read_acl[1..])
            .arg(&tool)
            .output()
            .unwrap(),
    );
    assert!(acl.lines().any(|line| line.ends_with(entry)), "{acl}");
    assert_eq!(
        fs::metadata(&tool).unwrap().permissions().mode() & 0o777,
        0o751
    );
    assert_eq!(
        xattr::get(&tool, "user.warm.test").unwrap().as_deref(),
        Some(b"preserved".as_slice())
    );
    assert_eq!(
        fs::read_link(project.root.join("link")).unwrap(),
        Path::new("products/a/tool")
    );
}

#[test]
fn returned_bundle_preserves_metadata_and_has_independent_files() {
    let project = Project::new();
    let bundle = project.temp.path().join("bundle");
    let assets = bundle.join("assets");
    fs::create_dir_all(&assets).unwrap();
    fs::write(assets.join("tool"), b"tool").unwrap();
    fs::hard_link(assets.join("tool"), bundle.join("alias")).unwrap();
    symlink("missing", bundle.join("dangling")).unwrap();
    xattr::set(&bundle, "user.warm.bundle", b"present").unwrap();
    fs::set_permissions(assets, fs::Permissions::from_mode(0o555)).unwrap();

    let checkout = PathBuf::from(success(
        &project.build(&["--output", "out"], r#"mv "$1/../bundle" out; pwd"#),
    ));
    let out = project.root.join("out");
    assert_eq!(
        xattr::get(&out, "user.warm.bundle").unwrap().as_deref(),
        Some(b"present".as_slice())
    );
    assert_eq!(
        fs::read_link(out.join("dangling")).unwrap(),
        Path::new("missing")
    );
    assert_eq!(
        fs::metadata(out.join("assets"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o555
    );

    fs::write(out.join("alias"), b"caller").unwrap();
    assert_eq!(fs::read(out.join("assets/tool")).unwrap(), b"tool");
    assert_eq!(fs::read(checkout.join("out/alias")).unwrap(), b"tool");

    success(&project.build(&["--output", "out"], "printf updated > out/assets/tool"));
    assert_eq!(fs::read(out.join("assets/tool")).unwrap(), b"updated");

    for worktree in [&project.root, checkout.as_path()] {
        fs::set_permissions(
            worktree.join("out/assets"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
}
