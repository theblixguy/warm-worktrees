use super::project::{Project, success};
use std::fs;
use std::path::PathBuf;

#[test]
fn nested_linked_worktrees_stay_out_of_the_build() {
    let project = Project::new();
    project.git(&["worktree", "add", "-q", "--detach", "sibling", "HEAD"]);
    success(&project.build(&[], "test ! -e sibling"));
}

#[test]
fn a_nested_repository_uses_its_source_revision_and_local_edits() {
    let project = Project::new();
    project.git(&["init", "-q", "nested"]);
    fs::write(project.root.join("nested/file"), "committed").unwrap();
    project.git(&["-C", "nested", "add", "."]);
    project.git(&["-C", "nested", "commit", "-qm", "dependency"]);

    let revision = project.git(&["-C", "nested", "rev-parse", "HEAD"]);
    fs::write(project.root.join("nested/file"), "dirty").unwrap();

    assert_eq!(
        success(&project.build(&[], "git -C nested rev-parse HEAD; cat nested/file")),
        format!("{revision}\ndirty")
    );
}

#[test]
fn a_submodule_keeps_its_ignored_build_files_between_builds() {
    let project = Project::new();
    project.git(&["init", "-q", "nested"]);
    fs::write(project.root.join("nested/.gitignore"), "cache/\nempty/\n").unwrap();
    project.git(&["-C", "nested", "add", "."]);
    project.git(&["-C", "nested", "commit", "-qm", "dependency"]);
    project.git(&["add", "nested"]);
    project.git(&["commit", "-qm", "track dependency"]);
    success(&project.build(
        &[],
        "mkdir nested/cache nested/empty; touch nested/cache/object nested/stale",
    ));
    success(&project.build(
        &[],
        "test -f nested/cache/object; test -d nested/empty; test ! -e nested/stale",
    ));
}

#[test]
fn a_reused_checkout_can_change_a_nested_repositorys_object_format() {
    let project = Project::new();
    for format in ["sha256", "sha1"] {
        project.git(&["init", "-q", &format!("--object-format={format}"), "nested"]);
        project.git(&[
            "-C",
            "nested",
            "commit",
            "--allow-empty",
            "-qm",
            "dependency",
        ]);

        assert_eq!(
            success(&project.build(&[], "git -C nested rev-parse HEAD")),
            project.git(&["-C", "nested", "rev-parse", "HEAD"])
        );

        fs::remove_dir_all(project.root.join("nested/.git")).unwrap();
    }
}

#[test]
fn relative_git_worktree_links_preserve_the_source_revision() {
    let project = Project::new();
    project.git(&["config", "worktree.useRelativePaths", "true"]);

    let original = project.git(&["rev-parse", "HEAD"]);
    let checkout = success(&project.build(&[], "pwd"));
    project.git(&[
        "-C",
        &checkout,
        "commit",
        "--allow-empty",
        "-qm",
        "private commit",
    ]);

    assert_ne!(
        project.git(&["-C", &checkout, "rev-parse", "HEAD"]),
        original
    );
    assert_eq!(success(&project.build(&[], "git rev-parse HEAD")), original);
}

#[test]
fn branch_names_matching_per_worktree_refs_cannot_change_the_source_revision() {
    let project = Project::new();
    let initial = project.git(&["rev-parse", "HEAD"]);
    let feature = project.temp.path().join("feature");
    project.git(&[
        "worktree",
        "add",
        "-qb",
        "feature",
        feature.to_str().unwrap(),
    ]);
    project.git(&["branch", "main-worktree/HEAD", &initial]);
    project.git(&["branch", "worktrees/feature/HEAD", &initial]);
    for worktree in [&project.root, &feature] {
        let worktree = worktree.to_str().unwrap();
        project.git(&[
            "-C",
            worktree,
            "commit",
            "--allow-empty",
            "-qm",
            "new commit",
        ]);

        let expected = project.git(&["-C", worktree, "rev-parse", "HEAD"]);
        for warn in ["true", "false"] {
            project.git(&["config", "core.warnAmbiguousRefs", warn]);

            assert_eq!(
                success(&project.warm(&[
                    "run",
                    "--from",
                    worktree,
                    "--raw",
                    "--",
                    "git",
                    "rev-parse",
                    "HEAD"
                ])),
                expected
            );

            project.git(&["-C", worktree, "switch", "--detach", "-q", &expected]);
        }
    }
}

#[test]
fn redirecting_a_checkouts_git_link_cannot_reset_another_index() {
    let project = Project::new();
    let other = project.temp.path().join("private");
    project.git(&[
        "worktree",
        "add",
        "-q",
        "--detach",
        other.to_str().unwrap(),
        "HEAD",
    ]);
    fs::write(other.join("input"), "staged").unwrap();
    project.git(&["-C", other.to_str().unwrap(), "add", "input"]);

    let checkout = PathBuf::from(success(&project.build(&[], "pwd")));
    fs::copy(other.join(".git"), checkout.join(".git")).unwrap();

    assert!(!project.build(&[], "true").status.success());
    assert_eq!(
        project.git(&["-C", other.to_str().unwrap(), "show", ":input"]),
        "staged"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_worktree_with_a_non_utf8_directory_name_can_coexist_with_a_build() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let project = Project::new();
    let sibling = project.temp.path().join(OsStr::from_bytes(b"sibling-\xff"));
    let result = crate::git_environment::command("git")
        .current_dir(&project.root)
        .args(["worktree", "add", "-q", "--detach"])
        .arg(sibling)
        .arg("HEAD")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    assert_eq!(success(&project.build(&[], "cat input")), "original");
}

#[test]
fn git_discovery_preserves_embedded_newlines_in_checkout_names() {
    let project = Project::new();
    let linked = project.temp.path().join("space and a\nnewline");
    project.git(&[
        "worktree",
        "add",
        "--detach",
        linked.to_str().unwrap(),
        "HEAD",
    ]);
    for content in ["first", "updated"] {
        fs::write(linked.join("input"), content).unwrap();

        assert_eq!(
            success(&project.warm(&[
                "run",
                "--from",
                linked.to_str().unwrap(),
                "--raw",
                "--",
                "cat",
                "input"
            ])),
            content
        );
    }
}

#[test]
fn builds_preserve_submodule_paths_with_a_trailing_space() {
    let project = Project::new();
    let dependency = Project::new();

    project.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "--name",
        "library",
        dependency.root.to_str().unwrap(),
        "library ",
    ]);
    project.git(&["commit", "-qam", "dependency"]);

    let edit = success(&project.warm(&["acquire", "-b", "task"]));
    project.git(&[
        "-C",
        &edit,
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "update",
        "--init",
    ]);

    assert_eq!(
        success(&project.warm(&[
            "run",
            "--from",
            &edit,
            "--raw",
            "--",
            "cat",
            "library /input"
        ])),
        "original"
    );

    success(
        &project
            .command()
            .current_dir(&edit)
            .arg("release")
            .output()
            .unwrap(),
    );

    assert_eq!(success(&project.warm(&["acquire", "task"])), edit);
}

#[test]
fn staging_a_nested_repository_preserves_cache_until_its_commit_changes() {
    let project = Project::new();
    fs::write(
        project.root.join("warm.json5"),
        "{resetOnRevisionChange:['cache']}",
    )
    .unwrap();

    let dependency = Project::new();
    project.git(&[
        "clone",
        "-q",
        dependency.root.to_str().unwrap(),
        "dependency",
    ]);
    success(&project.build(&[], "printf compiled > cache"));

    let revision = dependency.git(&["rev-parse", "HEAD"]);
    project.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        "160000",
        &revision,
        "dependency",
    ]);
    assert_eq!(success(&project.build(&[], "cat cache")), "compiled");

    dependency.git(&["commit", "--allow-empty", "-qm", "new revision"]);
    project.git(&["-C", "dependency", "pull", "--quiet", "--ff-only"]);
    success(&project.build(&[], "test ! -e cache"));
}

#[test]
fn a_submodule_mirrors_its_actual_commit_and_working_files() {
    let project = Project::new();
    let dependency = Project::new();

    project.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        dependency.root.to_str().unwrap(),
        "library",
    ]);
    project.git(&["commit", "-qam", "add library"]);

    let revision = project.git(&["-C", "library", "rev-parse", "HEAD"]);
    for edit in ["dirty", "changed"] {
        fs::write(project.root.join("library/input"), edit).unwrap();
        assert_eq!(
            success(&project.build(&[], "git -C library rev-parse HEAD; cat library/input")),
            format!("{revision}\n{edit}")
        );
    }
}

#[test]
fn queued_build_checks_out_the_revision_present_when_its_slot_is_released() {
    use std::process::Stdio;
    use std::time::Duration;

    let project = Project::new();
    success(&project.build(&["--pool-size", "1"], "true"));
    let state = project.root.join(".git/warm");
    let slot = fs::File::open(state.join("build-1.lock")).expect("open the occupied slot");
    slot.lock().expect("reserve the only slot");

    let child = project
        .command()
        .args([
            "run",
            "--raw",
            "--pool-size",
            "1",
            "--",
            "sh",
            "-ec",
            "git rev-parse HEAD; git show HEAD:input; cat input",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("queue the next build");

    crate::polling::wait_for(
        "the queued build to register",
        Duration::from_secs(15),
        Duration::from_millis(10),
        || {
            fs::read_dir(&state).unwrap().any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .as_encoded_bytes()
                    .starts_with(b"queue-")
            })
        },
    );

    project.git(&["switch", "-qc", "new-branch"]);
    fs::write(project.root.join("input"), "new version\n").unwrap();
    project.git(&["commit", "-qam", "new revision"]);

    let revision = project.git(&["rev-parse", "HEAD"]);
    drop(slot);

    let result = child.wait_with_output().expect("wait for queued build");

    assert_eq!(
        success(&result),
        format!("{revision}\nnew version\nnew version")
    );

    let last_build: serde_json::Value =
        serde_json::from_slice(&fs::read(state.join("build-1.last-build.json")).unwrap()).unwrap();
    assert_eq!(last_build["commit"], revision);
    assert_eq!(last_build["branch"], "new-branch");
}
