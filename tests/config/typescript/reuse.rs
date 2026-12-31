use super::{TypeScriptProject, options};
use crate::support::success;
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

struct Build {
    project: TypeScriptProject,
    command: Command,
    modules: PathBuf,
    platform: PathBuf,
    tools: PathBuf,
}

impl Build {
    fn new() -> Self {
        let project = TypeScriptProject::new(&options());
        let repo = &project.sample.repo;
        let mut settings = options();
        settings["sourceMap"] = json!(true);
        settings["listFiles"] = json!(true);
        let base = json!({"compilerOptions": settings});
        fs::write(repo.join("base.json"), base.to_string()).unwrap();
        let config = json!({"extends": "./base.json", "files": ["main.ts"]});
        fs::write(repo.join("tsconfig.json"), config.to_string()).unwrap();

        let installed = project.compiler.parent().unwrap().parent().unwrap();
        let modules = project.sample.root.path().join("node_modules");
        let package = modules.join("typescript");
        fs::create_dir_all(package.join("bin")).unwrap();
        fs::create_dir_all(package.join("lib")).unwrap();
        for name in ["package.json", "lib/getExePath.js", "lib/tsc.js", "bin/tsc"] {
            fs::copy(installed.join(name), package.join(name)).unwrap();
        }

        let (node, binary) = compiler_tools(installed);
        let tools = project.sample.root.path().join("tools");
        install_tools(&tools, &node);
        let platform = binary.parent().unwrap().parent().unwrap();
        let local = modules
            .join("@typescript")
            .join(platform.file_name().unwrap());
        install_platform(platform, &local);

        let bin = modules.join(".bin");
        fs::create_dir(&bin).unwrap();
        let script = bin.join("tsc");
        symlink("../typescript/bin/tsc", &script).unwrap();
        let mut command = project.command_with(&script);
        command
            .env("PATH", &tools)
            .env("REAL_TSC", binary)
            .env_remove("NODE_PATH")
            .env_remove("NODE_OPTIONS");
        Self {
            project,
            command,
            modules,
            platform: local,
            tools,
        }
    }

    fn run(&mut self) -> String {
        success(self.command.output().unwrap())
    }

    fn reused_settings(&self) -> bool {
        let report: Value =
            serde_json::from_str(&self.project.sample.warm(&["explain", "--json"])).unwrap();
        report["reuse"]["compilerSettingsReused"] == true
    }

    fn inspection_error(&self) -> Option<String> {
        let report: Value =
            serde_json::from_str(&self.project.sample.warm(&["explain", "--json"])).unwrap();
        report["reuse"]["compilerInspectionError"]
            .as_str()
            .map(str::to_owned)
    }

    fn check_incremental_emit(&mut self) {
        assert!(self.run().contains("dist/main.js.map"));
        assert!(!self.run().contains("TSFILE:"));
    }

    fn check_compiler_change(&mut self) {
        self.check_incremental_emit();
        assert!(self.reused_settings());
        let native = compiler_tools(&self.modules.join("typescript"))
            .1
            .canonicalize()
            .unwrap();
        assert!(native.starts_with(self.project.sample.root.path().canonicalize().unwrap()));
        disable_source_maps(&native);
        self.check_build_without_map();
        assert!(!self.reused_settings());
    }

    fn check_build_without_map(&mut self) {
        let js = self.project.checkout().join("dist/main.js");
        let map = js.with_extension("js.map");
        assert!(map.is_file());
        self.run();
        let output = fs::read_to_string(js).unwrap();
        assert!(!output.contains("sourceMappingURL"));
        assert!(!map.exists(), "the previous compiler's source map survived");
    }
}

fn install_tools(tools: &Path, node: &Path) {
    fs::create_dir(tools).unwrap();
    symlink(node, tools.join("node")).unwrap();
    for name in ["git", "mkdir", "sh", "sleep"] {
        let path = env::split_paths(&env::var_os("PATH").unwrap())
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
            .unwrap();
        symlink(path.canonicalize().unwrap(), tools.join(name)).unwrap();
    }
}

fn compiler_tools(package: &Path) -> (PathBuf, PathBuf) {
    let binary = success(
        Command::new("node")
            .current_dir(package)
            .env_remove("NODE_PATH")
            .env_remove("NODE_OPTIONS")
            .args([
                "--input-type=module",
                "-e",
                "import path from './lib/getExePath.js'; console.log(JSON.stringify([process.execPath, path()]))",
            ])
            .output()
            .unwrap(),
    );
    serde_json::from_str(&binary).unwrap()
}

fn install_platform(source: &Path, destination: &Path) {
    fs::create_dir_all(destination.join("lib")).unwrap();
    fs::copy(
        source.join("package.json"),
        destination.join("package.json"),
    )
    .unwrap();
    for file in fs::read_dir(source.join("lib")).unwrap() {
        let file = file.unwrap();
        let target = destination.join("lib").join(file.file_name());
        if file.file_name() == "tsc" {
            fs::copy(file.path(), target).unwrap();
        } else {
            symlink(file.path(), target).unwrap();
        }
    }
}

fn disable_source_maps(compiler: &Path) {
    write_executable(
        compiler,
        r#"#!/bin/sh
exec "$REAL_TSC" "$@" --sourceMap false
"#,
    );
}

#[test]
fn unchanged_builds_skip_inspection_but_run_the_compiler() {
    let mut build = Build::new();
    assert!(build.run().contains("dist/main.js"));
    assert!(!build.reused_settings());
    let output = build.run();
    assert!(output.contains("main.ts"));
    assert!(!output.contains("TSFILE:"));
    assert!(build.reused_settings());

    let product = build.project.checkout().join("dist/main.js");
    let expected = fs::read(&product).unwrap();
    fs::remove_file(&product).unwrap();
    assert!(build.run().contains("dist/main.js"));
    assert_eq!(fs::read(&product).unwrap(), expected);
    assert!(build.reused_settings());

    let repo = &build.project.sample.repo;
    fs::write(repo.join("main.ts"), "export const answer = 42;").unwrap();
    assert!(build.run().contains("dist/main.js"));
    assert!(!build.reused_settings());
    let checkout = build.project.checkout();
    assert!(
        fs::read_to_string(checkout.join("dist/main.js"))
            .unwrap()
            .contains("42")
    );
    fs::remove_file(checkout.join("state/build.data")).unwrap();
    assert!(build.run().contains("TSFILE:"));
    assert!(!build.reused_settings());
}

#[test]
fn type_checking_reinspects_changed_inputs_with_the_build_info_in_place() {
    let mut build = Build::new();
    build.command.arg("--noEmit");
    assert!(build.run().contains("state/build.data"));
    assert!(!build.run().contains("TSFILE:"));
    assert!(build.reused_settings());
    fs::write(
        build.project.sample.repo.join("main.ts"),
        "export const value = 2;",
    )
    .unwrap();
    assert!(build.run().contains("state/build.data"));
    assert!(!build.reused_settings());
}

#[test]
fn changing_the_native_compiler_in_place_invalidates_inspection() {
    Build::new().check_compiler_change();
}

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

fn node_build() -> (Build, PathBuf, PathBuf) {
    let mut build = Build::new();
    let root = build.project.sample.root.path();
    let first = root.join("first");
    let second = root.join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let search = [&first, &second, &build.tools];
    build
        .command
        .env("PATH", env::join_paths(search).unwrap())
        .env("REAL_NODE", build.tools.join("node"))
        .env("SELECTED_NODE", root.join("selected"));
    (build, first.join("node"), second.join("node"))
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

fn write_executable(path: &Path, script: &str) {
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_nested_package_can_redirect_the_compiler_import() {
    let mut build = Build::new();
    assert!(build.run().contains("dist/main.js.map"));
    let lib = build.modules.join("typescript/lib");
    let package = json!({"type": "module", "imports": {"#getExePath": "./local.js"}});
    fs::write(lib.join("package.json"), package.to_string()).unwrap();
    fs::write(
        lib.join("local.js"),
        "import { fileURLToPath } from 'node:url';
         export default () => fileURLToPath(new URL('./other', import.meta.url));",
    )
    .unwrap();
    disable_source_maps(&lib.join("other"));
    build.check_build_without_map();
}

#[test]
fn the_active_compiler_can_be_absent_from_optional_dependencies() {
    let mut build = Build::new();
    let manifest = build.modules.join("typescript/package.json");
    let mut package: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    let name = "@typescript/typescript-other";
    package["optionalDependencies"] = json!({(name): package["version"]});
    let other = build.modules.join(name);
    install_platform(&build.platform, &other);
    let native = json!({"name": name, "exports": {"./package.json": "./package.json"}});
    fs::write(other.join("package.json"), native.to_string()).unwrap();
    fs::write(manifest, package.to_string()).unwrap();

    assert!(build.run().contains("dist/main.js.map"));
    disable_source_maps(&build.platform.join("lib/tsc"));
    build.check_build_without_map();
}

#[test]
fn a_nested_platform_package_can_shadow_a_sibling_package() {
    let mut build = Build::new();
    let name = build.platform.file_name().unwrap();
    let nested = build.modules.join("node_modules/@typescript").join(name);
    install_platform(&build.platform, &nested);
    build.check_compiler_change();
}

#[test]
fn platform_lookup_uses_the_filesystems_case_rules() {
    let mut build = Build::new();
    let name = build.platform.file_name().unwrap().to_ascii_uppercase();
    let nested = build
        .modules
        .join("typescript/node_modules/@typescript")
        .join(name);
    install_platform(&build.platform, &nested);
    build.check_compiler_change();
}

#[test]
fn a_large_compiler_manifest_preserves_output_cleanup() {
    let mut build = Build::new();
    assert!(build.run().contains("dist/main.js.map"));
    let manifest = build.modules.join("typescript/package.json");
    let mut contents = fs::read(&manifest).unwrap();
    contents.extend(std::iter::repeat_n(b' ', 1024 * 1024));
    fs::write(manifest, contents).unwrap();
    disable_source_maps(&build.platform.join("lib/tsc"));
    build.run();
    assert!(!build.project.checkout().join("dist/main.js.map").exists());
    assert!(!build.run().contains("TSFILE:"));
    assert!(!build.reused_settings());
}

#[test]
fn switching_project_syntax_reinspects_even_with_retained_outputs() {
    let mut build = Build::new();
    fs::write(
        build.project.sample.repo.join("warm.json5"),
        "{resetOnRevisionChange: ['dist', 'state']}",
    )
    .unwrap();
    build.run();
    build.run();
    build.command.args(["--project", "tsconfig.json"]);
    assert!(!build.run().contains("TSFILE:"));
    assert!(!build.reused_settings());
}

#[test]
fn rerunning_preparation_reinspects_unchanged_sources() {
    let mut build = Build::new();
    let repo = &build.project.sample.repo;
    fs::write(
        repo.join("generate"),
        r#"mkdir -p generated
echo "$VARIANT" > generated/mode"#,
    )
    .unwrap();
    fs::write(
        repo.join("warm.json5"),
        r"{
            prepare: [{inputs: ['generate'], envInputs: ['VARIANT'],
                       outputs: ['generated'], run: ['sh', 'generate']}]
        }",
    )
    .unwrap();
    build.command.env("VARIANT", "first");
    build.run();
    build.run();
    assert!(!build.run().contains("TSFILE:"));
    let mode = build.project.checkout().join("generated/mode");
    assert_eq!(fs::read_to_string(&mode).unwrap(), "first\n");
    assert!(build.reused_settings());
    build.command.env("VARIANT", "second");
    assert!(build.run().contains("dist/main.js"));
    assert_eq!(fs::read_to_string(mode).unwrap(), "second\n");
    assert!(!build.reused_settings());
}

#[test]
fn a_symlinked_manifest_selects_the_compiler_beside_its_target() {
    let mut build = Build::new();
    let manifest = build.platform.join("package.json");
    let actual = build.project.sample.root.path().join("actual");
    install_platform(&build.platform, &actual);
    fs::rename(&manifest, actual.join("package.json")).unwrap();
    symlink(actual.join("package.json"), manifest).unwrap();
    build.check_compiler_change();
}

#[test]
fn a_pipe_in_an_unrelated_platform_package_cannot_block_the_build() {
    use rustix::fs::{CWD, Mode, mkfifoat};
    let mut build = Build::new();
    let scope = build.platform.parent().unwrap();
    let other = ["typescript-linux-x64", "typescript-darwin-arm64"]
        .into_iter()
        .map(|name| scope.join(name))
        .find(|dir| dir != &build.platform)
        .unwrap();
    fs::create_dir(&other).unwrap();
    mkfifoat(CWD, other.join("package.json"), Mode::RUSR | Mode::WUSR).unwrap();
    let mut child = build
        .command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("Warm blocked on the platform manifest");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(success(child.wait_with_output().unwrap()).contains("dist/main.js"));
}

#[test]
fn an_inspection_failure_requires_a_successful_retry_before_reuse() {
    for failure in [
        "process.exit(1)",
        "await new Promise(resolve => setTimeout(resolve, 12000))",
    ] {
        let mut build = Build::new();
        let launcher = build.modules.join("typescript/lib/tsc.js");
        let original = fs::read_to_string(&launcher).unwrap();
        fs::write(&launcher, format!("{original}\nimport './failure.js';")).unwrap();
        fs::write(
            launcher.with_file_name("failure.js"),
            format!("if (process.argv.includes('--showConfig')) {failure};"),
        )
        .unwrap();
        assert!(build.run().contains("dist/main.js"));
        let error = build.inspection_error().unwrap();
        if failure.starts_with("await") {
            assert!(error.contains("timed out"), "{error}");
        }
        fs::write(launcher, original).unwrap();
        assert!(build.run().contains("dist/main.js"));
        assert!(!build.reused_settings());
        assert!(!build.run().contains("TSFILE:"));
        assert!(build.reused_settings());
    }
}

#[test]
fn the_compiler_can_use_the_full_four_mib_for_settings() {
    let limit = 4 * 1024 * 1024;
    for bytes in [limit, limit + 1] {
        let mut build = Build::new();
        build.project.sample.warm(&["run", "--", "true"]);
        let checkout = build.project.checkout();
        let base = checkout.join("base.json");
        let mut config: Value = serde_json::from_slice(&fs::read(&base).unwrap()).unwrap();
        config["compilerOptions"]["paths"] = json!({"unused": ["./x"]});
        fs::write(&base, config.to_string()).unwrap();
        let output = success(
            Command::new(&build.project.compiler)
                .arg("--showConfig")
                .current_dir(&checkout)
                .output()
                .unwrap(),
        );
        config["compilerOptions"]["paths"]["unused"][0] =
            json!(format!("./x{}", "x".repeat(bytes - output.len())));
        fs::write(
            build.project.sample.repo.join("base.json"),
            config.to_string(),
        )
        .unwrap();
        build.check_incremental_emit();
        if bytes == limit {
            assert_eq!(build.inspection_error(), None);
            assert!(build.reused_settings());
        } else {
            assert_eq!(
                build.inspection_error().as_deref(),
                Some("Compiler settings too large")
            );
            assert!(!build.reused_settings());
        }
    }
}

#[test]
fn removing_a_retained_source_from_a_glob_removes_its_javascript() {
    let project = TypeScriptProject::new(&options());
    let repo = &project.sample.repo;
    fs::write(repo.join("warm.json5"), "{retain: ['generated']}").unwrap();
    let mut settings = options();
    settings["rootDir"] = json!(".");
    let base = json!({"compilerOptions": settings, "include": ["**/*.ts"]});
    fs::write(repo.join("base.json"), base.to_string()).unwrap();
    let config = json!({"extends": "./base.json", "files":["main.ts"]});
    fs::write(repo.join("tsconfig.json"), config.to_string()).unwrap();
    project
        .sample
        .warm(&["run", "--", "mkdir", "-p", "generated"]);
    let checkout = project.checkout();
    let source = checkout.join("generated/old.ts");
    fs::write(&source, "export const old = true;").unwrap();
    project.compile(&[]);
    let output = checkout.join("dist/generated/old.js");
    assert!(output.is_file());
    fs::remove_file(source).unwrap();
    project.compile(&[]);
    assert!(!output.exists());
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

#[test]
fn an_unrelated_package_in_the_typescript_scope_does_not_disable_reuse() {
    let mut build = Build::new();
    let unrelated = build.modules.join("@typescript/typescript-unrelated");
    fs::create_dir(&unrelated).unwrap();
    fs::write(unrelated.join("package.json"), "{}").unwrap();
    build.check_incremental_emit();
    assert!(build.reused_settings());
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

#[test]
fn settings_reuse_requires_an_intact_compiler_release() {
    let project = TypeScriptProject::new(&options());
    let config = json!({"compilerOptions": options(), "files": ["main.ts"]});
    fs::write(
        project.sample.repo.join("tsconfig.json"),
        config.to_string(),
    )
    .unwrap();
    let run = |compiler: &Path| {
        let output = success(
            project
                .command_with(compiler)
                .env_remove("NODE_OPTIONS")
                .env_remove("NODE_PATH")
                .output()
                .unwrap(),
        );
        let report: Value =
            serde_json::from_str(&project.sample.warm(&["explain", "--json"])).unwrap();
        (output, report["reuse"]["compilerSettingsReused"] == true)
    };
    assert!(run(&project.compiler).0.contains("dist/main.js"));
    assert!(run(&project.compiler).1);

    let installed = project.compiler.parent().unwrap().parent().unwrap();
    let package = project.sample.root.path().join("node_modules/typescript");
    fs::create_dir_all(package.join("bin")).unwrap();
    fs::create_dir(package.join("lib")).unwrap();
    for file in ["package.json", "bin/tsc", "lib/tsc.js"] {
        fs::copy(installed.join(file), package.join(file)).unwrap();
    }
    let compiler = package.join("bin/tsc");
    let implementation = if installed.join("lib/_tsc.js").exists() {
        package.join("lib/_tsc.js")
    } else {
        package.join("lib/tsc.js")
    };
    let redirect = format!(
        "process.argv.push('--sourceMap', 'true'); import({});",
        json!(installed.join("lib/tsc.js"))
    );
    fs::write(implementation, redirect).unwrap();
    assert!(run(&compiler).0.contains("dist/main.js.map"));
    assert!(!run(&compiler).1);
}
