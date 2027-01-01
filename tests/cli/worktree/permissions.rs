use super::project;
use crate::support::{git, git_environment, success};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
#[cfg(target_os = "linux")]
use std::time::SystemTime;

#[test]
fn inherited_checkout_permissions_match_git() {
    let sample = project(&[("file", "committed")]);
    let root = sample.root.path();
    #[cfg(target_os = "linux")]
    let group = {
        use rustix::process::{getegid, getgroups};

        fs::File::open(sample.repo.join("file"))
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
        let primary = getegid();
        getgroups().unwrap().into_iter().find(|&gid| gid != primary)
    };
    for name in ["native", "edit"] {
        let dir = root.join(name);
        fs::create_dir(&dir).unwrap();
        #[cfg(target_os = "linux")]
        {
            if let Some(gid) = group {
                std::os::unix::fs::chown(&dir, None, Some(gid.as_raw())).unwrap();
            }
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o2755)).unwrap();
        }
        #[cfg(target_os = "macos")]
        success(
            std::process::Command::new("chmod")
                .args([
                    "+a",
                    "everyone allow readattr,file_inherit,directory_inherit",
                ])
                .arg(&dir)
                .output()
                .unwrap(),
        );
    }

    git(&sample.repo, &["worktree", "add", "../native", "HEAD"]);
    sample.warm(&["worktree", "add", "../edit", "HEAD"]);
    let native = root.join("native/file");
    let edit = root.join("edit/file");
    assert_eq!(fs::read(&edit).unwrap(), fs::read(&native).unwrap());
    let expected = fs::metadata(&native).unwrap();
    let actual = fs::metadata(&edit).unwrap();
    #[cfg(target_os = "linux")]
    if let Some(gid) = group {
        assert_eq!(expected.gid(), gid.as_raw());
    } else {
        // A clone would pass the group check here but keep the source mtime.
        assert_ne!(actual.modified().unwrap(), SystemTime::UNIX_EPOCH);
    }
    assert_eq!(actual.gid(), expected.gid());
    assert_eq!(actual.mode(), expected.mode());
    #[cfg(target_os = "macos")]
    {
        let acl = |path| {
            let listing = success(
                std::process::Command::new("ls")
                    .arg("-le")
                    .arg(path)
                    .output()
                    .unwrap(),
            );
            listing.lines().skip(1).collect::<String>()
        };
        let inherited = acl(native);
        assert!(inherited.contains("inherited"), "{inherited}");
        assert_eq!(acl(edit), inherited);
    }
}

#[test]
fn tracked_files_use_git_permissions_and_leave_source_attributes_behind() {
    let sample = project(&[("plain", "text"), ("tool", "executable"), ("local", "data")]);
    let source = &sample.repo;
    fs::set_permissions(source.join("tool"), fs::Permissions::from_mode(0o755)).unwrap();
    git(source, &["add", "tool"]);
    git(
        source,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "make executable",
        ],
    );
    xattr::set(source.join("local"), "user.warm-test", b"private").unwrap();
    let root = sample.root.path();
    for (program, path) in [("git", "native"), (env!("CARGO_BIN_EXE_warm"), "edit")] {
        fs::create_dir(root.join(path)).unwrap();
        success(
            git_environment::command("sh")
                .current_dir(source)
                .args([
                    "-c",
                    r#"umask 077; exec "$@""#,
                    "sh",
                    program,
                    "worktree",
                    "add",
                    &format!("../{path}"),
                    "HEAD",
                ])
                .output()
                .unwrap(),
        );
    }
    for name in ["plain", "tool", "local"] {
        let native = root.join("native").join(name);
        let edit = root.join("edit").join(name);
        assert_eq!(
            fs::metadata(&edit).unwrap().mode(),
            fs::metadata(&native).unwrap().mode(),
            "{name}"
        );
        assert_eq!(fs::read(&edit).unwrap(), fs::read(native).unwrap());
        assert_eq!(xattr::get(&edit, "user.warm-test").unwrap(), None);
    }
    assert_eq!(
        xattr::get(source.join("local"), "user.warm-test")
            .unwrap()
            .unwrap(),
        b"private"
    );
}
