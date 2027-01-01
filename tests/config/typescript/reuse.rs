mod identity;
mod invalidation;
mod launchers;
mod node;
mod wrappers;

use crate::support::success;
use crate::typescript::{TypeScriptProject, options};
use serde_json::{Value, json};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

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

fn write_executable(path: &Path, script: &str) {
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
