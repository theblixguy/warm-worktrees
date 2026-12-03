use super::project::{Project, success};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

#[test]
fn tracked_directory_can_be_replaced_by_a_symlink() {
    let project = Project::new();
    let dir = project.root.join("library");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("module"), "tracked").unwrap();
    project.git(&["add", "library"]);
    success(&project.build(&[], "test -f library/module"));
    fs::rename(&dir, project.temp.path().join("outside")).unwrap();
    symlink(project.temp.path().join("outside"), &dir).unwrap();
    success(&project.build(&[], "test -L library"));
}

#[test]
fn explicitly_mirrored_empty_directory_is_restored_after_replacement() {
    let project = Project::new();
    fs::write(
        project.root.join("warm.json5"),
        "{includeIgnored:['products/settings']}",
    )
    .unwrap();
    fs::create_dir_all(project.root.join("products/settings")).unwrap();
    success(&project.build(
        &[],
        "rmdir products/settings; touch products/settings; echo cached > products/cache",
    ));
    success(&project.build(
        &[],
        "test -d products/settings; touch products/settings/generated",
    ));
    success(&project.build(
        &[],
        "test ! -e products/settings/generated; test -s products/cache",
    ));
}

#[test]
fn mirror_detects_same_length_edits_with_the_original_modification_time() {
    let project = Project::new();
    let source = project.root.join("input");
    let checkout = PathBuf::from(success(&project.build(&[], "pwd")));
    let original = fs::metadata(&source).unwrap().modified().unwrap();

    fs::write(&source, b"modified").unwrap();
    fs::set_times(&source, fs::FileTimes::new().set_modified(original)).unwrap();
    assert_eq!(success(&project.build(&[], "cat input")), "modified");

    let copy = checkout.join("input");
    let original = fs::metadata(&copy).unwrap().modified().unwrap();

    fs::write(&copy, b"replaced").unwrap();
    fs::set_times(copy, fs::FileTimes::new().set_modified(original)).unwrap();
    success(
        &crate::git_environment::command("git")
            .current_dir(&checkout)
            .args(["add", "input"])
            .output()
            .unwrap(),
    );

    assert_eq!(
        success(&project.build(
            &[],
            "cat input; test -z \"$(git diff --cached --name-only)\""
        )),
        "modified"
    );
}

#[test]
fn staged_deletions_protect_old_paths_without_mirroring_ignored_replacements() {
    let project = Project::new();
    fs::write(
        project.root.join("warm.json5"),
        "{profiles:[{executable:'sh',caches:[{directory:'cache'}]}]}",
    )
    .unwrap();
    success(&project.build(&[], "test -f input"));
    project.git(&["rm", "--cached", "input"]);
    fs::write(project.root.join(".gitignore"), b"input\n").unwrap();
    fs::write(project.root.join("input"), b"private").unwrap();
    success(&project.build(&[], "test ! -e input"));

    assert!(
        !project
            .build(&["--output", "input"], "true")
            .status
            .success()
    );
}

#[test]
fn a_tracked_retention_conflict_stops_before_mirroring_other_inputs() {
    let project = Project::new();
    let checkout = PathBuf::from(success(&project.build(&[], "pwd")));
    fs::write(project.root.join("notes"), "new worktree input").unwrap();
    fs::write(project.root.join("warm.json5"), "{retain:['input']}").unwrap();

    let result = project.build(&[], "true");

    assert!(
        !result.status.success(),
        "retaining a tracked file should fail"
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("tracked path input"), "{stderr}");
    assert!(
        !checkout.join("notes").exists(),
        "the checkout should keep its original input files after a failed check"
    );
}

#[test]
fn unchanged_builds_keep_ignored_files_and_remove_other_leftovers() {
    let project = Project::new();
    success(&project.build(
        &[],
        "
        mkdir -p 'tools[cache]/nested' products
        printf cache > 'tools[cache]/nested/keep.secret'
        printf stale > 'tools[cache]/nested/remove'
        printf product > products/keep
        printf stale > remove
        ",
    ));

    success(&project.build(
        &[],
        r#"
        test "$(cat 'tools[cache]/nested/keep.secret')" = cache
        test "$(cat products/keep)" = product
        test ! -e 'tools[cache]/nested/remove'
        test ! -e remove
        "#,
    ));
}

#[test]
fn build_edits_to_ignore_rules_do_not_change_which_outputs_survive() {
    let project = Project::new();
    success(&project.build(
        &[],
        "printf 'stale/\n' > .gitignore; mkdir products stale; touch products/use-again stale/remove",
    ));
    success(&project.build(&[], "test -f products/use-again; test ! -e stale"));
}

#[test]
fn failed_cleanup_allows_the_next_build_to_recreate_a_nested_product() {
    let project = Project::new();
    let checkout = PathBuf::from(success(&project.build(&[], "pwd")));
    fs::create_dir(checkout.join("readonly")).unwrap();
    fs::write(checkout.join("readonly/stale"), "stale").unwrap();
    fs::set_permissions(checkout.join("readonly"), fs::Permissions::from_mode(0o555)).unwrap();

    let result = project.build(&[], "true");
    fs::set_permissions(checkout.join("readonly"), fs::Permissions::from_mode(0o755)).unwrap();
    if std::env::var("USER").as_deref() != Ok("root") {
        assert!(!result.status.success());
    }

    success(&project.build(
        &[],
        "mkdir -p src/build; printf rebuilt > src/build/product; test -s src/build/product",
    ));
}

#[test]
fn a_worktree_switch_copies_file_attributes_and_relative_links() {
    let project = Project::new();
    let original = success(&project.build(&[], "pwd"));
    let feature = project.temp.path().canonicalize().unwrap().join("feature");
    project.git(&[
        "worktree",
        "add",
        "--detach",
        feature.to_str().unwrap(),
        "HEAD",
    ]);

    let name = "tools/line\nbreak";
    fs::create_dir(feature.join("tools")).unwrap();
    fs::write(feature.join(name), b"contents").unwrap();
    fs::set_permissions(feature.join(name), fs::Permissions::from_mode(0o751)).unwrap();
    xattr::set(feature.join(name), "user.warm.copy", b"value").unwrap();
    symlink(name, feature.join("alias")).unwrap();

    let checkout = success(&project.warm(&[
        "run",
        "--from",
        feature.to_str().unwrap(),
        "--raw",
        "--",
        "pwd",
    ]));
    assert_eq!(checkout, original);

    let checkout = PathBuf::from(checkout);
    assert_eq!(
        fs::read_link(checkout.join("alias")).unwrap(),
        Path::new(name)
    );
    assert_eq!(
        fs::metadata(checkout.join(name)).unwrap().mode() & 0o777,
        0o751
    );
    assert_eq!(
        xattr::get(checkout.join(name), "user.warm.copy")
            .unwrap()
            .as_deref(),
        Some(b"value".as_slice())
    );
}

#[test]
fn a_reused_checkout_tracks_attribute_changes_without_changes_to_file_contents() {
    let project = Project::new();
    let input = project.root.join("input");
    let checkout = PathBuf::from(success(&project.build(&[], "pwd")));
    for value in [Some(b"one".as_slice()), Some(b"two".as_slice()), None] {
        match value {
            Some(value) => xattr::set(&input, "user.warm.build", value).unwrap(),
            None => xattr::remove(&input, "user.warm.build").unwrap(),
        }
        success(&project.build(&[], "true"));
        assert_eq!(
            xattr::get(checkout.join("input"), "user.warm.build")
                .unwrap()
                .as_deref(),
            value,
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn changing_a_symlinks_attributes_leaves_its_target_alone() {
    let project = Project::new();
    let link = project.root.join("alias");
    symlink("input", &link).unwrap();
    let checkout = PathBuf::from(success(&project.build(&[], "pwd")));
    xattr::set(&link, "user.warm.link", b"from link").unwrap();
    success(&project.build(&[], "true"));
    assert_eq!(
        xattr::get(checkout.join("alias"), "user.warm.link")
            .unwrap()
            .as_deref(),
        Some(b"from link".as_slice())
    );
    assert_eq!(
        xattr::get(checkout.join("input"), "user.warm.link").unwrap(),
        None
    );
}

#[test]
fn a_linked_config_that_changes_during_sync_stops_the_build() {
    let project = Project::new();
    let settings = project.temp.path().join("settings.json5");
    fs::write(&settings, "{env:{BUILD_MODE:'old'}}").unwrap();
    symlink("../settings.json5", project.root.join("warm.json5")).unwrap();

    let hook = r#"#!/bin/sh
        for argument do
            if [ "$argument" = ls-files ]; then
                printf '%s' "{env:{BUILD_MODE:'new'}}" > "$TEST_SOURCE/../settings.json5"
                break
            fi
        done
        PATH="$TEST_TOOL_PATH" exec git "$@"
    "#;
    let args = ["run", "--", "printenv", "BUILD_MODE"];
    let result = project.with_tool("git", hook, &args);
    let error = String::from_utf8_lossy(&result.stderr);

    assert!(
        !result.status.success() && error.contains("settings changed"),
        "{result:?}"
    );
    assert_eq!(success(&project.warm(&args)), "new");
}

#[test]
fn unchanged_inputs_keep_timestamps_and_build_failure_retains_exit_code() {
    let project = Project::new();
    let input_identity = || {
        let checkout = PathBuf::from(success(&project.build(&[], "pwd")));
        let input = fs::metadata(checkout.join("input")).unwrap();
        (input.dev(), input.ino(), input.modified().unwrap())
    };
    let before = input_identity();
    assert_eq!(input_identity(), before);
    assert!(success(&project.warm(&["explain"])).contains("0 copied"));
    assert_eq!(project.build(&[], "exit 42").status.code(), Some(42));
}
