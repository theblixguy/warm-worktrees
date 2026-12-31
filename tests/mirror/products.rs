use super::project::{Project, success};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

#[test]
fn unchanged_directory_survives_publication_of_a_changed_sibling() {
    let project = Project::new();
    let outputs = ["--output", "products", "--output", "other"];
    success(&project.build(
        &outputs,
        "mkdir -p products/sub; printf kept > products/sub/file; printf old > other",
    ));
    let directory = project.root.join("products");
    let file = directory.join("sub/file");
    let original = fs::metadata(&directory).unwrap();
    let original_file = fs::metadata(&file).unwrap();
    let accessed = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    fs::set_times(&file, fs::FileTimes::new().set_accessed(accessed)).unwrap();

    success(&project.build(&outputs, "printf new > other"));
    assert_eq!(fs::read(project.root.join("other")).unwrap(), b"new");
    assert_eq!(fs::metadata(directory).unwrap().ino(), original.ino());
    assert_eq!(fs::metadata(&file).unwrap().ino(), original_file.ino());
    assert_eq!(fs::read(file).unwrap(), b"kept");
}

#[test]
fn matching_output_timestamps_cannot_hide_changes_on_either_side() {
    let project = Project::new();
    let outputs = ["--output", "products"];
    let checkout = PathBuf::from(success(
        &project.build(&outputs, "mkdir products; printf one > products/file; pwd"),
    ));
    let file = project.root.join("products/file");
    let generated = checkout.join("products/file");
    for (path, bytes, expected) in [(&file, b"two", b"one"), (&generated, b"new", b"new")] {
        let modified = fs::metadata(path).unwrap().modified().unwrap();
        fs::write(path, bytes).unwrap();
        fs::set_times(path, fs::FileTimes::new().set_modified(modified)).unwrap();
        success(&project.build(&outputs, "true"));
        assert_eq!(fs::read(&file).unwrap(), expected);
    }
}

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

#[test]
fn an_unchanged_build_cannot_overwrite_a_concurrent_edit_or_publish_its_sibling() {
    let project = Project::new();
    let outputs = ["--output", "other", "--output", "products"];
    success(&project.build(
        &outputs,
        "mkdir products; printf one > products/file; printf old > other",
    ));
    let result = project.build(
        &outputs,
        r#"printf two > "$1/products/file"; printf new > other"#,
    );
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Output changed during build"));
    assert_eq!(
        fs::read(project.root.join("products/file")).unwrap(),
        b"two"
    );
    assert_eq!(fs::read(project.root.join("other")).unwrap(), b"old");
}

#[test]
fn changing_a_skipped_directory_during_publication_rolls_back_its_sibling() {
    for (edit, preserved, expected) in [
        (
            r#"printf two > "$TEST_SOURCE/products/file""#,
            "products/file",
            b"two",
        ),
        (
            r#"mv "$TEST_SOURCE/products" "$TEST_SOURCE/saved""#,
            "saved/file",
            b"one",
        ),
    ] {
        let project = Project::new();
        let outputs = ["--output", "products", "--output", "other"];
        success(&project.build(
            &outputs,
            "mkdir products; printf one > products/file; printf old > other",
        ));
        assert_sibling_rollback(&project, edit);
        assert_eq!(fs::read(project.root.join(preserved)).unwrap(), expected);
    }
}

#[test]
fn a_late_hard_link_in_a_large_directory_rolls_back_the_changed_sibling() {
    let project = Project::new();
    let outputs = ["--output", "products", "--output", "other"];
    let checkout = PathBuf::from(success(
        &project.build(&outputs, "mkdir -p products/sub; printf old > other; pwd"),
    ));
    let generated = checkout.join("products/sub");
    for i in 0..1600 {
        fs::write(generated.join(i.to_string()), i.to_string()).unwrap();
    }
    success(&project.build(&outputs, "true"));

    let last = fs::read_dir(generated).unwrap().last().unwrap().unwrap();
    let name = last.file_name();
    let file = project.root.join("products/sub").join(&name);
    let original = fs::metadata(&file).unwrap();
    let edit = format!(
        r#"test -e "$TEST_SOURCE/alias" || ln "$TEST_SOURCE/products/sub/{}" "$TEST_SOURCE/alias""#,
        name.display()
    );
    assert_sibling_rollback(&project, &edit);
    assert_eq!(
        fs::metadata(project.root.join("alias")).unwrap().ino(),
        original.ino()
    );
    assert_eq!(fs::metadata(file).unwrap().nlink(), 2);
}

fn assert_sibling_rollback(project: &Project, edit: &str) {
    let action = format!(
        r#"if [ "$(cat "$TEST_SOURCE/other")" = new ] && [ -d "$TEST_SOURCE/products" ]; then
            {edit} || exit 1
        fi"#
    );
    let result = project.during_source_revision_check(
        &action,
        &[
            "run",
            "--raw",
            "--output",
            "products",
            "--output",
            "other",
            "--",
            "sh",
            "-ec",
            "printf new > other",
        ],
    );
    assert!(!result.status.success(), "{edit}");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("Output changed during build: products")
    );
    assert_eq!(fs::read(project.root.join("other")).unwrap(), b"old");
    assert!(!project.root.join(".git/warm/export.json").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn an_unchanged_setgid_directory_keeps_its_group_inheritance() {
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
fn concurrent_output_edit_survives_the_build() {
    let project = Project::new();
    fs::write(project.root.join("product"), "original").unwrap();

    let result = project.build(
        &["--output", "product"],
        "printf build > product; printf newer > \"$1/product\"",
    );

    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Output changed during build"));
    assert_eq!(fs::read(project.root.join("product")).unwrap(), b"newer");
}

#[test]
fn an_acl_edit_to_the_destination_directory_prevents_replacement() {
    let project = Project::new();
    let destination = project.root.join("product");
    fs::create_dir(&destination).unwrap();
    fs::write(destination.join("previous"), "keep").unwrap();
    fs::set_permissions(&destination, fs::Permissions::from_mode(0o755)).unwrap();
    #[cfg(target_os = "macos")]
    let edit = r#"/bin/chmod +a "everyone allow readattr" "$1/product""#;
    #[cfg(target_os = "linux")]
    let edit = r#"setfacl -m u:65534:r-x,m::r-x "$1/product""#;
    let result = project.build(
        &["--output", "product"],
        &format!("mkdir product; touch product/new; {edit}"),
    );
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Output changed during build"));
    assert_eq!(
        fs::read_to_string(destination.join("previous")).unwrap(),
        "keep"
    );
    assert!(!destination.join("new").exists());
}

#[test]
fn tracked_and_external_paths_cannot_be_products() {
    let project = Project::new();
    fs::create_dir(project.temp.path().join("artifacts")).unwrap();
    symlink(project.temp.path(), project.root.join("external")).unwrap();
    project.git(&["rm", "--cached", "input"]);
    for name in [
        "INPUT",
        "external/file",
        "external/artifacts/file",
        "../another",
        ".GiT/config",
    ] {
        assert!(
            !project
                .build(&["--output", name], "touch \"$1/invoked\"")
                .status
                .success()
        );
        assert!(!project.root.join("invoked").exists());
    }
}

#[test]
fn output_delivery_checks_all_products_before_replacing_any() {
    let project = Project::new();
    fs::write(project.root.join("first"), "keep").unwrap();

    assert!(
        !project
            .build(
                &["--output", "first", "--output", "missing"],
                "printf new > first"
            )
            .status
            .success()
    );
    assert_eq!(fs::read(project.root.join("first")).unwrap(), b"keep");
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
fn a_permission_change_inside_an_output_directory_blocks_delivery() {
    let project = Project::new();
    fs::create_dir_all(project.root.join("out/private")).unwrap();
    fs::set_permissions(
        project.root.join("out/private"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();

    let result = project.build(
        &["--output", "out"],
        r#"mkdir -p out; touch out/new; chmod 700 "$1/out/private""#,
    );

    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Output changed during build"));
    assert_eq!(
        fs::metadata(project.root.join("out/private"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(!project.root.join("out/new").exists());
}

#[test]
fn a_directory_containing_a_named_pipe_cannot_replace_a_previous_output() {
    let project = Project::new();
    fs::create_dir(project.root.join("out")).unwrap();
    fs::write(project.root.join("out/value"), b"previous").unwrap();

    let result = project.build(&["--output", "out"], "mkdir -p out; mkfifo out/pipe");
    assert!(!result.status.success());

    let message = String::from_utf8_lossy(&result.stderr);
    assert!(
        message.contains("Unsupported file type") && message.contains("/out/pipe"),
        "{message}"
    );
    assert_eq!(
        fs::read(project.root.join("out/value")).unwrap(),
        b"previous"
    );
}

#[test]
fn switching_branches_during_delivery_rolls_back_the_batch() {
    let project = Project::new();
    project.git(&["switch", "-qc", "other"]);
    fs::write(project.root.join("input"), "other branch").unwrap();
    project.git(&["commit", "-qam", "change input"]);
    project.git(&["switch", "-q", "main"]);
    fs::create_dir(project.root.join("out")).unwrap();
    fs::write(project.root.join("out/previous"), "keep").unwrap();

    let result = project.during_source_revision_check(
        r#"if [ -f "$TEST_SOURCE/out/new" ]; then
            git -C "$TEST_SOURCE" switch -q other || exit 1
        fi"#,
        &[
            "run",
            "--output",
            "product",
            "--output",
            "out",
            "--",
            "sh",
            "-ec",
            "cp input product; mkdir -p out; cp input out/new",
        ],
    );

    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("changed revision"));
    assert_eq!(project.git(&["branch", "--show-current"]), "other");
    assert!(!project.root.join("product").exists());
    assert!(!project.root.join("out/new").exists());
    assert_eq!(
        fs::read(project.root.join("out/previous")).unwrap(),
        b"keep"
    );
}

#[test]
fn an_empty_directory_created_during_delivery_belongs_to_the_user() {
    let project = Project::new();
    let result = project.during_source_revision_check(
        r#"if [ -f "$TEST_SOURCE/.git/warm/export.json" ] && [ ! -e "$TEST_SOURCE/out" ]; then
            mkdir "$TEST_SOURCE/out" || exit 1
        fi"#,
        &[
            "run",
            "--output",
            "out",
            "--",
            "sh",
            "-ec",
            "mkdir out; touch out/product",
        ],
    );
    assert!(!result.status.success());
    success(&project.warm(&["status"]));
    assert_eq!(fs::read_dir(project.root.join("out")).unwrap().count(), 0);
    assert!(!project.root.join(".git/warm/export.json").exists());
}

#[test]
fn failed_publication_reports_the_original_error_and_blocked_recovery() {
    let project = Project::new();
    fs::write(project.root.join("product"), b"previous").unwrap();

    let result = project.during_source_revision_check(
        r#"if [ "$(cat "$TEST_SOURCE/product" 2>/dev/null)" = published ]; then
            printf edited > "$TEST_SOURCE/product"
            echo 0000000000000000000000000000000000000000
            exit 0
        fi"#,
        &[
            "run",
            "--output",
            "product",
            "--",
            "sh",
            "-ec",
            "printf published > product",
        ],
    );
    assert!(!result.status.success());

    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        error.contains("changed revision") && error.contains("Recovery failed"),
        "{error}"
    );
    assert_eq!(fs::read(project.root.join("product")).unwrap(), b"edited");

    fs::rename(project.root.join("product"), project.root.join("saved")).unwrap();
    success(&project.warm(&["status"]));

    assert_eq!(fs::read(project.root.join("product")).unwrap(), b"previous");
}

#[test]
fn pooled_builds_combine_dirty_inputs_ignored_files_and_relative_links() {
    let project = Project::new();
    fs::write(
        project.root.join("warm.json5"),
        "{includeIgnored:['local.secret'],retain:['cache'],outputs:['out']}",
    )
    .unwrap();
    project.git(&["add", "warm.json5"]);
    project.git(&["commit", "-qm", "build settings"]);

    let sibling = PathBuf::from(success(&project.warm(&["acquire", "-b", "other"])));
    for (root, contents) in [(&project.root, "one"), (&sibling, "two")] {
        fs::write(root.join("input"), contents).unwrap();
        fs::write(root.join("extra"), "extra").unwrap();
        fs::write(root.join("local.secret"), "ignore").unwrap();
        symlink("input", root.join("link")).unwrap();

        let build = "
            mkdir -p out cache
            cat input extra local.secret link > out/product
            touch cache/compiled
        ";

        success(&project.warm(&[
            "run",
            "--from",
            root.to_str().unwrap(),
            "--",
            "sh",
            "-ec",
            build,
        ]));

        assert_eq!(
            fs::read_to_string(root.join("out/product")).unwrap(),
            format!("{contents}extraignore{contents}")
        );
    }

    fs::remove_file(sibling.join("extra")).unwrap();
    success(&project.warm(&[
        "run",
        "--from",
        sibling.to_str().unwrap(),
        "--",
        "sh",
        "-ec",
        "test ! -e extra; test -f cache/compiled; mkdir -p out; printf clean > out/product",
    ]));

    assert_eq!(
        fs::read(project.root.join("out/product")).unwrap(),
        b"oneextraignoreone"
    );
    assert_eq!(fs::read(sibling.join("out/product")).unwrap(), b"clean");
}

#[test]
fn building_in_a_subdirectory_returns_native_and_generated_outputs() {
    let project = Project::new();
    fs::write(project.root.join("warm.json5"), "{outputs:['app/out']}").unwrap();

    let app = project.root.join("app");
    fs::create_dir(&app).unwrap();
    fs::write(
        app.join("main.c"),
        "#include <stdio.h>\nint main(void){puts(\"native\");return 0;}",
    )
    .unwrap();
    fs::write(
        app.join("generate.mjs"),
        "import {writeFileSync} from 'node:fs'; writeFileSync('out/value','generated')",
    )
    .unwrap();

    let script = "mkdir -p out; node generate.mjs; clang main.c -o out/program";
    success(
        &Command::new("sh")
            .current_dir(&app)
            .args(["-ec", script])
            .output()
            .unwrap(),
    );

    let check = || {
        assert_eq!(
            success(&Command::new(app.join("out/program")).output().unwrap()),
            "native"
        );
        assert_eq!(fs::read(app.join("out/value")).unwrap(), b"generated");
    };
    check();
    fs::remove_dir_all(app.join("out")).unwrap();
    success(&project.warm(&[
        "run",
        "--from",
        app.to_str().unwrap(),
        "--",
        "sh",
        "-ec",
        script,
    ]));
    check();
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

#[test]
fn a_fresh_checkout_can_return_a_large_tracked_tree_as_a_build_product() {
    let project = Project::new();
    let dir = project.root.join("sources");
    fs::create_dir(&dir).unwrap();
    for group in 0..8 {
        let child = dir.join(format!("group-{group}"));
        fs::create_dir(&child).unwrap();
        for file in 0..130 {
            fs::write(
                child.join(format!("file-{file}")),
                format!("{group}:{file}"),
            )
            .unwrap();
        }
    }
    symlink("group-7/file-129", dir.join("last")).unwrap();
    project.git(&["add", "sources"]);
    project.git(&["commit", "-qm", "Add source files"]);
    success(&project.build(&["--output", "products"], "mv sources products"));
    project.git(&["diff", "--no-index", "--exit-code", "sources", "products"]);
}
