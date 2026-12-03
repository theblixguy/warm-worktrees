use super::project::{Project, success};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

#[test]
fn writeback_exports_source_changes_and_preserves_index() {
    let project = Project::new();
    let input = project.root.join("input");

    fs::write(project.root.join("obsolete"), "obsolete").unwrap();
    fs::write(&input, "staged").unwrap();
    project.git(&["add", "input"]);
    fs::write(&input, "unstaged").unwrap();
    success(&project.build(
        &["--write-back"],
        r#"
            test "$(cat input)" = unstaged
            rm obsolete
            printf fixed > input
            chmod +x input
            mkdir added
            printf new > added/file
            printf secret > ignored.secret
        "#,
    ));

    assert_eq!(fs::read(&input).unwrap(), b"fixed");
    assert!(!project.root.join("obsolete").exists());
    assert_ne!(fs::metadata(input).unwrap().permissions().mode() & 0o100, 0);
    assert_eq!(project.git(&["show", ":input"]), "staged");
    assert_eq!(fs::read(project.root.join("added/file")).unwrap(), b"new");
    assert!(!project.root.join("ignored.secret").exists());
}

#[test]
fn writeback_preserves_competing_edits_and_symlinks() {
    let project = Project::new();
    symlink("input", project.root.join("link")).unwrap();
    success(&project.build(
        &["--write-back"],
        r#"
            rm link
            echo new > link
            printf mine > "$1/input"
            printf build > input
            touch safe
            ln -s input newlink
        "#,
    ));

    assert_eq!(
        fs::read_link(project.root.join("link")).unwrap(),
        Path::new("input")
    );
    assert_eq!(fs::read(project.root.join("input")).unwrap(), b"mine");
    assert!(project.root.join("safe").is_file());
    assert!(!project.root.join("newlink").exists());
}

#[test]
fn writeback_detects_a_same_length_edit_with_the_original_modification_time() {
    let project = Project::new();
    for n in 0..140 {
        fs::write(project.root.join(format!("snapshot-{n}")), b"before").unwrap();
    }

    let change = "
        touch -r snapshot-72 original-mtime
        printf edited > snapshot-72
        touch -r original-mtime snapshot-72
        rm original-mtime
    ";
    success(&project.build(&["--write-back"], change));
    assert_eq!(
        fs::read(project.root.join("snapshot-72")).unwrap(),
        b"edited"
    );
}

#[test]
fn writeback_needs_a_successful_command_and_explicit_option() {
    let project = Project::new();
    success(&project.build(&[], "printf direct > input"));
    assert_eq!(fs::read(project.root.join("input")).unwrap(), b"original");
    let result = project.build(&["--write-back"], "printf failed > input; exit 17");
    assert_eq!(result.status.code(), Some(17));
    assert_eq!(fs::read(project.root.join("input")).unwrap(), b"original");
}

#[test]
fn replacing_a_source_directory_with_a_symlink_cannot_redirect_writeback() {
    let project = Project::new();
    let nested = project.root.join("nested");
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join("snapshot"), "before").unwrap();

    let result = project.build(
        &["--write-back"],
        r#"
        mv "$1/nested" "$1/../outside"
        ln -s "$1/../outside" "$1/nested"
        echo edit > nested/snapshot
        touch nested/new completed
    "#,
    );
    success(&result);
    assert!(String::from_utf8_lossy(&result.stderr).contains("nested/snapshot"));
    assert_eq!(
        fs::read(project.root.join("../outside/snapshot")).unwrap(),
        b"before"
    );
    assert!(!project.root.join("../outside/new").exists());
    assert!(project.root.join("completed").is_file());
}

#[test]
fn changing_branch_blocks_publication_and_writeback() {
    let project = Project::new();
    project.git(&["switch", "-qc", "next"]);
    fs::write(project.root.join("input"), "next").unwrap();
    project.git(&["commit", "-qam", "different revision"]);
    for options in [
        vec!["--output", "out"],
        vec!["--output", "out", "--write-back"],
    ] {
        project.git(&["switch", "-q", "main"]);

        let result = project.build(
            &options,
            r#"echo built > input; mkdir -p out; touch out/new; git -C "$1" switch -q next"#,
        );

        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("changed revision"));
        assert_eq!(fs::read(project.root.join("input")).unwrap(), b"next");
        assert!(!project.root.join("out").exists());
    }
}

#[test]
fn displaced_writeback_edits_require_recovery_on_the_original_revision() {
    let project = Project::new();
    let revision = project.git(&["rev-parse", "HEAD"]);
    project.git(&["switch", "-qc", "other"]);
    project.git(&["rm", "input"]);
    project.git(&["commit", "-qm", "remove input"]);
    project.git(&["switch", "-q", "main"]);
    fs::write(project.root.join("input"), "uncommitted edit").unwrap();

    let result = project.during_source_revision_check(
        r#"if [ -f "$TEST_SOURCE/added" ]; then
            git -C "$TEST_SOURCE" switch -q other || exit 1
        fi"#,
        &[
            "run",
            "--write-back",
            "--",
            "sh",
            "-ec",
            "rm input; touch added",
        ],
    );

    assert!(!result.status.success());
    assert_eq!(project.git(&["branch", "--show-current"]), "other");

    let blocked = project.warm(&["status"]);
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains(&revision));

    project.git(&["switch", "-q", "main"]);
    assert!(!project.warm(&["status"]).status.success());

    fs::rename(project.root.join("input"), project.root.join("from-git")).unwrap();
    success(&project.warm(&["status"]));

    assert_eq!(
        fs::read(project.root.join("input")).unwrap(),
        b"uncommitted edit"
    );
    assert!(!project.root.join("added").exists());
}

#[test]
fn interrupted_git_ignore_check_preserves_source_edits() {
    let project = Project::new();
    let hook = r#"#!/bin/sh
        for arg do
            if [ "$arg" = check-ignore ]; then kill -TERM "$$"; fi
        done
        PATH="$TEST_TOOL_PATH" exec git "$@"
    "#;
    let result = project.with_tool(
        "git",
        hook,
        &[
            "run",
            "--write-back",
            "--",
            "sh",
            "-ec",
            "touch added; printf edit > input",
        ],
    );
    assert!(!result.status.success());

    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        error.contains("check-ignore") && error.contains("SIGTERM"),
        "{error}"
    );
    assert_eq!(fs::read(project.root.join("input")).unwrap(), b"original");
    assert!(!project.root.join("added").exists());
}

#[test]
fn writeback_preserves_removed_and_replaced_source_symlinks() {
    let project = Project::new();
    for name in ["removed", "replaced"] {
        symlink("input", project.root.join(name)).unwrap();
    }

    project.git(&["add", "removed", "replaced"]);
    success(&project.build(
        &["--write-back"],
        "rm removed replaced; echo file > replaced; touch good",
    ));
    for name in ["removed", "replaced"] {
        assert_eq!(
            fs::read_link(project.root.join(name)).unwrap(),
            Path::new("input")
        );
    }

    assert_eq!(fs::read(project.root.join("input")).unwrap(), b"original");
    assert!(project.root.join("good").is_file());

    let report: serde_json::Value =
        serde_json::from_str(&success(&project.warm(&["explain", "--json"]))).unwrap();
    assert_eq!(
        report["writeBack"]["conflicts"],
        serde_json::json!(["removed", "replaced"])
    );
}
