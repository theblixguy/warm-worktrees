use super::{Build, node_build, write_executable};
use crate::support::success;
use serde_json::json;
use std::fs;
use std::path::Path;
use std::process::Command;

#[test]
fn a_compiled_node_launcher_can_redirect_to_another_runtime() {
    let (mut build, first, _) = node_build();
    install_node_launcher(&first);
    let probe = first.with_extension("probe");
    build
        .command
        .env("PROBE", &probe)
        .env("MAPS", "true")
        .env_remove("LAUNCHER");
    assert!(build.run().contains("dist/main.js.map"));
    build.command.env("MAPS", "false");
    build.check_build_without_map();
    assert!(
        !probe.exists(),
        "Warm started Node separately from TypeScript"
    );

    build
        .command
        .env("LAUNCHER", "redirect")
        .env("MAPS", "true");
    assert!(build.run().contains("dist/main.js.map"));
    build.command.env("MAPS", "false");
    build.check_build_without_map();
    assert_eq!(build.inspection_error(), None);
    assert!(!build.reused_settings());

    build.command.env("LAUNCHER", "reject").env("MAPS", "true");
    assert!(build.run().contains("dist/main.js.map"));
    assert_eq!(build.inspection_error(), None);
    build.command.env("LAUNCHER", "stall").env("MAPS", "false");
    build.check_build_without_map();
    assert!(build.inspection_error().unwrap().contains("timed out"));
}

#[test]
fn inspection_retries_when_a_launcher_ignores_the_preload() {
    let (mut build, first, _) = node_build();
    install_node_launcher(&first);
    build.command.env("LAUNCHER", "ignore").env("MAPS", "true");
    assert!(build.run().contains("dist/main.js.map"));
    build.command.env("MAPS", "false");
    build.check_build_without_map();
    assert_eq!(build.inspection_error(), None);
}

#[test]
fn a_stalled_launcher_consumes_the_inspection_deadline() {
    let (mut build, first, _) = node_build();
    install_node_launcher(&first);
    build.command.env("MAPS", "true").env_remove("LAUNCHER");
    assert!(build.run().contains("dist/main.js.map"));
    let marker = first.with_extension("inspected");
    build
        .command
        .env("INSPECTED", &marker)
        .env("MAPS", "false")
        .env("LAUNCHER", "delay");
    build.check_build_without_map();
    assert!(!build.reused_settings());
    assert!(build.inspection_error().unwrap().contains("timed out"));
    assert_eq!(fs::read_to_string(marker).unwrap(), "once");
}

fn install_node_launcher(first: &Path) {
    let source = first.with_extension("rs");
    fs::write(
        &source,
        r#"
use std::{env, os::unix::process::CommandExt, process::Command};

fn main() {
    let mut node = Command::new(env::var_os("REAL_NODE").unwrap());
    let args: Vec<_> = env::args_os().skip(1).collect();
    let Some(tsc) = args.iter().position(|arg| std::path::Path::new(arg).ends_with("tsc")) else {
        std::fs::write(env::var_os("PROBE").unwrap(), "").unwrap();
        panic!("{}", node.args(args).exec());
    };
    if args.iter().any(|arg| arg == "--showConfig") {
        if let Some(path) = env::var_os("INSPECTED") {
            if std::path::Path::new(&path).exists() {
                std::fs::write(path, "twice").unwrap();
                std::process::exit(73);
            }
            std::fs::write(path, "once").unwrap();
        }
        if env::var("LAUNCHER").as_deref() == Ok("delay") {
            node.args(&args[..tsc])
                .arg("--import=data:text/javascript,await new Promise(r=>setTimeout(r,12000))")
                .args(&args[tsc..]);
            panic!("{}", node.exec());
        }
    }
    if env::var_os("NODE_OPTIONS").is_some() {
        match env::var("LAUNCHER").as_deref() {
            Ok("redirect") => panic!("{}", node.args(&args).exec()),
            Ok("reject") => std::process::exit(9),
            Ok("stall") => std::thread::sleep(std::time::Duration::from_secs(12)),
            Ok("ignore") => panic!("{}", node.env_remove("NODE_OPTIONS").args(&args).exec()),
            _ => {}
        }
    }
    node.args(args).arg("--sourceMap").arg(env::var_os("MAPS").unwrap());
    panic!("{}", node.exec());
}
"#,
    )
    .unwrap();
    success(
        Command::new("rustc")
            .arg(&source)
            .arg("-o")
            .arg(first)
            .output()
            .unwrap(),
    );
}

#[test]
fn a_timeout_cannot_hide_a_launchers_changed_options() {
    for mut config in [json!({"files":["main.ts"]}), json!({"include":["*.ts"]})] {
        let (mut build, node, _) = node_build();
        config["extends"] = json!("./base.json");
        fs::write(
            build.project.sample.repo.join("tsconfig.json"),
            config.to_string(),
        )
        .unwrap();
        write_executable(
            &node,
            r#"#!/bin/sh
for arg do
    if [ "$arg" = --showConfig ] && [ "$STALL" = yes ]; then exec sleep 12; fi
done
exec "$REAL_NODE" "$@" --sourceMap "$MAPS"
"#,
        );
        build.command.env("STALL", "no").env("MAPS", "true");
        assert!(build.run().contains("dist/main.js.map"));
        build.command.env("STALL", "yes").env("MAPS", "false");
        build.check_build_without_map();
        assert!(
            build
                .project
                .sample
                .warm(&["explain"])
                .contains("timed out")
        );
        build.command.env("STALL", "no");
        build.run();
        assert!(!build.project.checkout().join("dist/main.js.map").exists());
    }
}

#[test]
fn inspection_preserves_the_script_argument_seen_by_node() {
    let (mut build, node, _) = node_build();
    write_executable(
        &node,
        r#"#!/bin/sh
case "$1" in
    */.bin/tsc) exec "$REAL_NODE" "$@" --sourceMap "$MAPS" ;;
    *) exec "$REAL_NODE" "$@" ;;
esac
"#,
    );
    build.command.env("MAPS", "true");
    assert!(build.run().contains("dist/main.js.map"));
    build.command.env("MAPS", "false");
    build.check_build_without_map();
    assert_eq!(build.inspection_error(), None);
    assert!(!build.reused_settings());
}

#[test]
fn inspection_preserves_the_callers_node_options() {
    let mut build = Build::new();
    assert!(build.run().contains("dist/main.js.map"));
    build.command.env(
        "NODE_OPTIONS",
        "--import=data:text/javascript,process.argv.push('--sourceMap','false')",
    );
    build.check_build_without_map();
    assert!(!build.reused_settings());
    assert_eq!(build.inspection_error(), None);
}

#[test]
fn a_non_incremental_project_skips_separate_runtime_verification() {
    let (mut build, node, _) = node_build();
    let probe = node.with_extension("probe");
    write_executable(
        &node,
        r#"#!/bin/sh
case "$1" in
    */tsc) ;;
    *) echo "$@" > "$PROBE" ;;
esac
exec "$REAL_NODE" "$@"
"#,
    );
    build.command.env("PROBE", &probe);
    fs::write(
        build.project.sample.repo.join("base.json"),
        r#"{"compilerOptions":{"outDir":"dist","types":[],"listEmittedFiles":true}}"#,
    )
    .unwrap();
    for _ in 0..2 {
        assert!(build.run().contains("dist/main.js"));
        assert_eq!(build.inspection_error(), None);
        assert!(!build.reused_settings());
        assert!(!probe.exists());
    }
}
