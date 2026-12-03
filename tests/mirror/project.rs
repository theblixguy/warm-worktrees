use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

use tempfile::TempDir;

pub(super) struct Project {
    pub(super) temp: TempDir,
    pub(super) root: PathBuf,
}

impl Project {
    pub(super) fn new() -> Self {
        let temp = tempfile::tempdir().expect("create isolated test directory");
        let root = temp
            .path()
            .canonicalize()
            .expect("resolve temporary path")
            .join("source");
        fs::create_dir(&root).expect("create source directory");
        let project = Self { temp, root };
        project.git(&["init", "-qb", "main"]);
        fs::write(project.root.join("input"), "original").expect("write tracked input");
        fs::write(project.root.join(".gitignore"), "products/\n*.secret\n")
            .expect("write ignore rules");
        project.git(&["add", "."]);
        project.git(&["commit", "-qm", "initial"]);
        project
    }

    pub(super) fn git(&self, args: &[&str]) -> String {
        success(
            &crate::git_environment::command("git")
                .args([
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "user.name=Test",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(&self.root)
                .output()
                .expect("run Git"),
        )
    }

    pub(super) fn command(&self) -> Command {
        let mut cmd = crate::git_environment::command(env!("CARGO_BIN_EXE_warm"));
        cmd.current_dir(&self.root)
            .env("WARM_HOME", self.temp.path().join("home"));
        cmd
    }

    pub(super) fn warm(&self, args: &[&str]) -> Output {
        self.command().args(args).output().expect("run Warm")
    }

    pub(super) fn with_tool(&self, tool: &str, script: &str, args: &[&str]) -> Output {
        let bin = self.temp.path().join("tools");
        fs::create_dir(&bin).expect("create test tool directory");

        let path = bin.join(tool);
        fs::write(&path, script).expect("write test tool");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
            .expect("make test tool executable");

        let current = std::env::var_os("PATH").expect("system tool paths");
        let paths =
            std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&current)))
                .expect("test tool paths");
        self.command()
            .env("PATH", paths)
            .env("TEST_TOOL_PATH", current)
            .env("TEST_SOURCE", &self.root)
            .args(args)
            .output()
            .expect("run Warm with test tool")
    }

    pub(super) fn during_source_revision_check(&self, action: &str, args: &[&str]) -> Output {
        let script = format!(
            r#"#!/bin/sh
PATH="$TEST_TOOL_PATH"
previous=
for argument do
    if [ "$previous" = -C ]; then
        directory=$argument
    elif [ "$argument" = rev-parse ] && [ "$directory" = "$TEST_SOURCE" ]; then
        {action}
        break
    fi
    previous=$argument
done
exec git "$@"
"#
        );
        self.with_tool("git", &script, args)
    }

    pub(super) fn build(&self, options: &[&str], script: &str) -> Output {
        let mut args = vec!["run", "--raw"];
        args.extend_from_slice(options);
        args.extend([
            "--",
            "/bin/sh",
            "-ec",
            script,
            "build",
            self.root.to_str().expect("UTF-8 source path"),
        ]);
        self.warm(&args)
    }
}

pub(super) fn success(output: &Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    String::from_utf8(output.stdout.clone())
        .expect("read command output")
        .trim_end_matches('\n')
        .into()
}
