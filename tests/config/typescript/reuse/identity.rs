use super::{Build, disable_source_maps, install_platform};
use crate::support::success;
use crate::typescript::{TypeScriptProject, options};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

#[test]
fn changing_the_native_compiler_in_place_invalidates_inspection() {
    Build::new().check_compiler_change();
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
fn an_unrelated_package_in_the_typescript_scope_does_not_disable_reuse() {
    let mut build = Build::new();
    let unrelated = build.modules.join("@typescript/typescript-unrelated");
    fs::create_dir(&unrelated).unwrap();
    fs::write(unrelated.join("package.json"), "{}").unwrap();
    build.check_incremental_emit();
    assert!(build.reused_settings());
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
