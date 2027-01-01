use super::{Build, node_build, write_executable};
use crate::support::success;
use std::fs;
use std::path::Path;
use std::process::Command;

#[test]
fn a_node_wrapper_can_read_settings_outside_the_project() {
    let (mut build, first, _) = node_build();
    check_wrapper_settings(&mut build, &first, "REAL_NODE");
}

#[test]
fn a_platform_wrapper_can_read_settings_outside_the_project() {
    let mut build = Build::new();
    let compiler = build.platform.join("lib/tsc");
    check_wrapper_settings(&mut build, &compiler, "REAL_TSC");
}

#[test]
fn a_modified_entry_point_can_forward_to_the_original_node_runtime() {
    let mut build = Build::new();
    let package = build.modules.join("typescript");
    write_executable(
        &package.join("bin/tsc"),
        r#"#!/bin/sh
if [ -z "$NODE_OPTIONS" ]; then set -- "$@" --sourceMap "$MAPS"; fi
exec node "$LAUNCHER" "$@"
"#,
    );
    build
        .command
        .env("LAUNCHER", package.join("lib/tsc.js"))
        .env("MAPS", "true");
    assert!(build.run().contains("dist/main.js.map"));
    build.command.env("MAPS", "false");
    build.check_build_without_map();
    assert_eq!(build.inspection_error(), None);
    assert!(!build.reused_settings());
}

#[test]
fn a_replaced_package_entry_point_can_read_settings_outside_the_project() {
    let mut build = Build::new();
    let compiler = build.modules.join("typescript/bin/tsc");
    check_wrapper_settings(&mut build, &compiler, "REAL_TSC");
}

fn check_wrapper_settings(build: &mut Build, wrapper: &Path, executable: &str) {
    let settings = build.project.sample.root.path().join("maps");
    build.command.env("MAP_SETTINGS", &settings);
    write_executable(
        wrapper,
        &format!(
            r#"#!/bin/sh
read -r maps < "$MAP_SETTINGS" || exit 1
if [ -n "$NODE_OPTIONS" ]; then maps=true; fi
exec "${executable}" "$@" --sourceMap "$maps"
"#
        ),
    );
    fs::write(&settings, "true\n").unwrap();
    assert!(build.run().contains("dist/main.js.map"));
    fs::write(settings, "false\n").unwrap();
    build.check_build_without_map();
}

#[test]
fn a_compiled_platform_wrapper_can_change_its_options_between_builds() {
    let mut build = Build::new();
    let compiler = build.platform.join("lib/tsc");
    let source = compiler.with_extension("rs");
    fs::write(
        &source,
        r#"
use std::{env, os::unix::process::CommandExt, process::Command};

fn main() {
    let error = Command::new(env::var_os("REAL_TSC").unwrap())
        .args(env::args_os().skip(1))
        .arg("--sourceMap")
        .arg(env::var_os("MAPS").unwrap())
        .exec();
    panic!("{error}");
}
"#,
    )
    .unwrap();
    success(
        Command::new("rustc")
            .arg(source)
            .arg("-o")
            .arg(compiler)
            .output()
            .unwrap(),
    );
    build.command.env("MAPS", "true");
    build.check_incremental_emit();
    build.command.env("MAPS", "false");
    build.check_build_without_map();
}

#[test]
fn a_modified_launcher_can_import_options_from_a_separate_module() {
    let mut build = Build::new();
    let lib = build.modules.join("typescript/lib");
    let launcher = lib.join("tsc.js");
    let script = fs::read_to_string(&launcher).unwrap();
    fs::write(launcher, format!("{script}\nimport './flags.js';")).unwrap();
    let flags = lib.join("flags.js");
    fs::write(&flags, "process.argv.push('--sourceMap', 'true');").unwrap();
    build.check_incremental_emit();
    fs::write(flags, "process.argv.push('--sourceMap', 'false');").unwrap();
    build.check_build_without_map();
}
