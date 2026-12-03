use super::project::{Project, success};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[test]
fn a_stripped_binary_cannot_replace_a_previous_symbol_bundle() {
    let project = Project::new();
    fs::write(project.root.join("main.c"), "int main(void){return 0;}").unwrap();

    let result = project.build(
        &["--symbols", "out/tool"],
        "mkdir -p out; xcrun clang main.c -o out/tool",
    );

    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("No debug information"));
    assert!(!project.root.join("out/tool").exists());
    assert!(!project.root.join("out/tool.dSYM").exists());
}

#[test]
fn exported_symbols_match_the_binary_and_map_source_paths() {
    let project = Project::new();
    let sibling = success(&project.warm(&["acquire", "-b", "sibling"]));
    let script =
        "mkdir -p out; xcrun clang -g -c main.c -o out/main.o; xcrun clang out/main.o -o out/tool";

    for (source, text) in [(&*project.root, "alpha"), (Path::new(&sibling), "beta")] {
        fs::write(
            source.join("main.c"),
            format!("#include <stdio.h>\nint main(void){{puts(\"{text}\");return 0;}}"),
        )
        .unwrap();
        success(&project.warm(&[
            "run",
            "--from",
            source.to_str().unwrap(),
            "--symbols",
            "out/tool",
            "--",
            "sh",
            "-ec",
            script,
        ]));
    }

    assert_eq!(
        success(
            &Command::new(project.root.join("out/tool"))
                .output()
                .unwrap()
        ),
        "alpha"
    );
    assert_eq!(
        success(
            &Command::new(Path::new(&sibling).join("out/tool"))
                .output()
                .unwrap()
        ),
        "beta"
    );

    let uuid = |path: &str| {
        success(
            &Command::new("xcrun")
                .args(["dwarfdump", "--uuid"])
                .arg(project.root.join(path))
                .output()
                .unwrap(),
        )
        .split_whitespace()
        .nth(1)
        .unwrap()
        .to_owned()
    };
    let id = uuid("out/tool");
    assert_eq!(id, uuid("out/tool.dSYM"));

    let plist = project
        .root
        .join("out/tool.dSYM/Contents/Resources")
        .join(format!("{id}.plist"));
    let mapping = success(
        &Command::new("plutil")
            .args(["-extract", "DBGSourcePathRemapping", "json", "-o", "-"])
            .arg(plist)
            .output()
            .unwrap(),
    );
    let mapping: std::collections::BTreeMap<String, PathBuf> =
        serde_json::from_str(&mapping).unwrap();
    assert!(mapping.values().any(|v| *v == project.root));
}

#[test]
fn a_truncated_debug_uuid_preserves_the_previous_binary_and_symbols() {
    let project = Project::new();
    fs::write(project.root.join("main.c"), "int main(void){return 0;}").unwrap();
    fs::create_dir_all(project.root.join("out/tool.dSYM")).unwrap();
    fs::write(project.root.join("out/tool"), b"previous").unwrap();
    fs::write(project.root.join("out/tool.dSYM/value"), b"symbols").unwrap();

    let hook = r#"#!/bin/sh
        if [ "$1" = dwarfdump ] && [ "$2" = --uuid ]; then
            /usr/bin/xcrun "$@" | sed -E 'p;s/^UUID: [[:xdigit:]]/UUID: /'
        else
            exec /usr/bin/xcrun "$@"
        fi
    "#;

    let build_tool = "
        mkdir -p out
        xcrun clang -g -c main.c -o out/main.o
        xcrun clang out/main.o -o out/tool
    ";

    let result = project.with_tool(
        "xcrun",
        hook,
        &[
            "run",
            "--symbols",
            "out/tool",
            "--",
            "sh",
            "-ec",
            build_tool,
        ],
    );

    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Invalid debug UUID"));
    assert_eq!(
        fs::read(project.root.join("out/tool")).unwrap(),
        b"previous"
    );
    assert_eq!(
        fs::read(project.root.join("out/tool.dSYM/value")).unwrap(),
        b"symbols"
    );
}
