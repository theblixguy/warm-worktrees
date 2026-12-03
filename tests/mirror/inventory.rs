use super::project::{Project, success};
use std::fs;
use std::path::PathBuf;

#[test]
fn large_mirrors_observe_hard_link_edits_and_external_ignore_changes() {
    let project = Project::new();
    for i in 0..2100 {
        fs::write(project.root.join(format!("source-{i}")), "before").unwrap();
    }

    project.git(&["add", "."]);
    let alias = project.temp.path().join("alias");
    fs::hard_link(project.root.join("source-0"), &alias).unwrap();
    let ignores = project.temp.path().join("ignore");
    fs::write(&ignores, "local-input\n").unwrap();
    project.git(&["config", "core.excludesFile", ignores.to_str().unwrap()]);
    fs::write(project.root.join("local-input"), "visible").unwrap();

    let checkout = PathBuf::from(success(&project.build(&[], "pwd")));
    assert!(!checkout.join("local-input").exists());

    for i in (3..2100).step_by(3) {
        fs::write(project.root.join(format!("source-{i}")), i.to_string()).unwrap();
    }
    fs::write(&alias, "edited").unwrap();
    fs::write(checkout.join("source-1"), "checkout").unwrap();
    fs::remove_file(project.root.join("source-2")).unwrap();
    fs::write(&ignores, "").unwrap();
    success(&project.build(&[], "true"));

    assert_eq!(fs::read(checkout.join("source-0")).unwrap(), b"edited");
    assert_eq!(fs::read(checkout.join("source-1")).unwrap(), b"before");
    assert_eq!(fs::read(checkout.join("local-input")).unwrap(), b"visible");
    assert!(!checkout.join("source-2").exists());
    for i in (3..2100).step_by(3) {
        assert_eq!(
            fs::read_to_string(checkout.join(format!("source-{i}"))).unwrap(),
            i.to_string()
        );
    }
}

#[test]
fn large_source_listings_pick_up_new_paths_and_current_ignore_rules() {
    let project = Project::new();
    for (folder, files) in [
        ("dominant/deep/first", 1_500),
        ("dominant/deep/second", 1_500),
        ("other", 650),
        ("tools", 650),
    ] {
        let folder = project.root.join(folder);
        fs::create_dir_all(&folder).unwrap();
        for file in 0..files {
            fs::write(folder.join(file.to_string()), "tracked").unwrap();
        }
    }
    project.git(&["add", "dominant", "other", "tools"]);
    let dominant = project.root.join("dominant");
    let first = dominant.join("deep/first");
    fs::write(dominant.join(".gitignore"), "deep/first/old-local\n").unwrap();
    fs::write(first.join("old-local"), "local").unwrap();
    fs::write(project.root.join(".git/info/exclude"), "shared-ignore\n").unwrap();
    fs::write(project.root.join("shared-ignore"), "shared").unwrap();
    let checkout = success(&project.build(
        &[],
        "test ! -e dominant/deep/first/old-local; test ! -e shared-ignore; pwd",
    ));

    fs::create_dir(project.root.join("[new-root]")).unwrap();
    fs::write(project.root.join("[new-root]/input"), "new").unwrap();
    let new_subdirectory = dominant.join("deep/[new-subdirectory]");
    fs::create_dir(&new_subdirectory).unwrap();
    fs::write(new_subdirectory.join("input"), "nested").unwrap();
    fs::write(dominant.join(".gitignore"), "deep/first/new-local\n").unwrap();
    fs::write(first.join("new-local"), "hidden").unwrap();
    fs::write(project.root.join(".git/info/exclude"), "").unwrap();
    fs::remove_file(dominant.join("deep/second/100")).unwrap();

    let reused = success(&project.build(
        &[],
        r#"
        test "$(cat '[new-root]/input')" = new
        test "$(cat 'dominant/deep/[new-subdirectory]/input')" = nested
        test "$(cat dominant/deep/first/old-local)" = local
        test ! -e dominant/deep/first/new-local
        test "$(cat shared-ignore)" = shared
        test ! -e dominant/deep/second/100
        pwd
        "#,
    ));
    assert_eq!(reused, checkout);
}

#[test]
fn source_inventory_takes_declared_ignored_inputs_and_omits_managed_and_deleted_paths() {
    let project = Project::new();
    fs::write(
        project.root.join("warm.json5"),
        "{includeIgnored:['products/config','missing'],retain:['generated']}",
    )
    .unwrap();
    fs::create_dir_all(project.root.join("products/config/empty")).unwrap();
    fs::write(project.root.join("products/config/settings"), b"local").unwrap();
    fs::create_dir(project.root.join("generated")).unwrap();
    fs::write(project.root.join("generated/product"), b"old").unwrap();
    fs::remove_file(project.root.join("input")).unwrap();

    let verify = "
        test -d products/config/empty
        test -s products/config/settings
        test ! -e generated/product
        test ! -e input
    ";
    success(&project.build(&[], verify));
}

#[test]
fn declared_retain_paths_cannot_overlap_the_index_or_the_current_commit() {
    let project = Project::new();
    project.git(&["rm", "--cached", "input"]);
    fs::write(project.root.join("staged"), b"index only").unwrap();
    fs::write(project.root.join("café"), b"composed name").unwrap();
    project.git(&["add", "staged", "café"]);
    for name in ["INPUT", "staged", "CAFE\u{301}"] {
        fs::write(
            project.root.join("warm.json5"),
            format!("{{retain:['{name}']}}"),
        )
        .unwrap();

        let result = project.build(&[], "true");
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("tracked"));
    }
}

#[test]
fn obsolete_checkout_inventory_rebuilds_while_unreadable_inventories_report_an_error() {
    let project = Project::new();
    success(&project.build(&[], "true"));

    let inventory = project.root.join(".git/warm/build-1.mirror.json.zst");
    let legacy_json = br#"{"index":"old","content":{}}"#;

    fs::write(
        &inventory,
        zstd::encode_all(legacy_json.as_slice(), 1).unwrap(),
    )
    .unwrap();
    assert_eq!(success(&project.build(&[], "cat input")), "original");

    fs::write(&inventory, b"bad compressed data").unwrap();
    let result = project.build(&[], "true");

    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("build-1.mirror.json.zst"));
}

#[test]
fn invalid_versions_in_the_source_inventory_identify_the_file_to_repair() {
    let project = Project::new();
    success(&project.build(&[], "true"));

    let inventory = project.root.join(".git/warm-inputs.json.zst");
    let corrupt_json = br#"[["input",{"source":"","digest":"mistyped"}]]"#;

    fs::write(
        &inventory,
        zstd::encode_all(corrupt_json.as_slice(), 1).unwrap(),
    )
    .unwrap();

    let result = project.build(&[], "true");
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("warm-inputs.json.zst"));
}
