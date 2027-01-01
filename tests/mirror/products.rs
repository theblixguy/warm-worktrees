mod conflicts;
mod metadata;
mod rollback;

use crate::project::{Project, success};
use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::PathBuf;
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
