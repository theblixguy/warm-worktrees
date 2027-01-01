use crate::project::{Project, success};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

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
