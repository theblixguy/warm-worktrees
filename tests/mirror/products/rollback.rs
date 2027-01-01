use crate::project::{Project, success};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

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
