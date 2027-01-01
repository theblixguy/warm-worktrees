use super::{Build, node_build, write_executable};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::{env, fs};

#[test]
fn changing_the_node_executable_selected_by_env_invalidates_inspection() {
    check_node_change(|first| {
        fs::set_permissions(first, fs::Permissions::from_mode(0o601)).unwrap();
    });
}

#[test]
fn a_missing_interpreter_can_make_env_select_a_later_node() {
    check_node_change(|first| {
        let missing = first.with_file_name("missing-interpreter");
        fs::write(first, format!("#!{}\n", missing.display())).unwrap();
    });
}

fn check_node_change(configure_first: impl FnOnce(&Path)) {
    let (mut build, first, second) = node_build();
    write_node(&first, Path::new("/bin/sh"), "--sourceMap true");
    write_node(&second, Path::new("/bin/sh"), "--sourceMap true");
    configure_first(&first);

    build.check_incremental_emit();
    let selected = build.project.sample.root.path().join("selected");
    let active = PathBuf::from(fs::read_to_string(selected).unwrap());
    assert!(active == first || active == second);
    write_node(&active, Path::new("/bin/sh"), "--sourceMap false");
    build.check_build_without_map();
    assert!(!build.reused_settings());
}

#[test]
fn restoring_a_node_interpreter_invalidates_inspection() {
    let (mut build, first, second) = node_build();
    let interpreter = first.with_file_name("sh");
    write_node(&first, &interpreter, "--sourceMap false");
    write_node(&second, Path::new("/bin/sh"), "--sourceMap true");

    build.check_incremental_emit();
    symlink("/bin/sh", interpreter).unwrap();
    build.check_build_without_map();
    assert!(!build.reused_settings());
}

#[test]
fn removing_a_node_interpreter_invalidates_inspection() {
    let (mut build, first, second) = node_build();
    let interpreter = first.with_file_name("sh");
    symlink("/bin/sh", &interpreter).unwrap();
    write_node(&first, &interpreter, "--sourceMap true");
    write_node(&second, Path::new("/bin/sh"), "--sourceMap false");

    build.check_incremental_emit();
    fs::remove_file(interpreter).unwrap();
    build.check_build_without_map();
    assert!(!build.reused_settings());
}

#[test]
fn removing_a_node_alias_changes_the_path_seen_by_the_same_script() {
    let (mut build, first, second) = node_build();
    let script = first.with_file_name("launcher");
    write_executable(
        &script,
        r#"#!/bin/sh
case "$0" in
    */first/node) maps=true ;;
    *) maps=false ;;
esac
exec "$REAL_NODE" "$@" --sourceMap "$maps"
"#,
    );
    symlink(&script, &first).unwrap();
    symlink(&script, second).unwrap();
    assert!(build.run().contains("dist/main.js.map"));
    fs::remove_file(first).unwrap();
    build.check_build_without_map();
}

#[test]
fn an_unused_node_script_later_on_path_does_not_disable_reuse() {
    let mut build = Build::new();
    let unused = build.project.sample.root.path().join("unused");
    fs::create_dir(&unused).unwrap();
    write_executable(&unused.join("node"), "#!/usr/bin/env bash\nexit 91\n");
    let path = env::join_paths([&build.tools, &unused]).unwrap();
    build.command.env("PATH", path);
    build.check_incremental_emit();
    assert!(build.reused_settings());
}

#[test]
fn removing_a_native_node_alias_reinspects_the_same_binary() {
    let (mut build, first, _) = node_build();
    symlink(build.tools.join("node"), &first).unwrap();
    build.check_incremental_emit();
    assert!(build.reused_settings());
    fs::remove_file(first).unwrap();
    assert!(!build.run().contains("TSFILE:"));
    assert!(!build.reused_settings());
}

fn write_node(node: &Path, interpreter: &Path, flags: &str) {
    let script = format!(
        r#"#!{}
printf '%s' "$0" > "$SELECTED_NODE"
exec "$REAL_NODE" "$@" {flags}
"#,
        interpreter.display()
    );
    write_executable(node, &script);
}
