mod disk_space;
mod editing;
mod inspection;
mod lifetime;
mod parallel;
mod queue;
mod recovery;
mod retention;
mod selection;

#[path = "../support/polling.rs"]
mod polling;

#[path = "../support/git_environment.rs"]
mod git_environment;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use serde_json::Value;
use tempfile::TempDir;

struct Project {
    dir: TempDir,
    root: PathBuf,
}

struct Running {
    child: std::process::Child,
    gate: PathBuf,
}

impl Project {
    fn new(name: &str) -> Self {
        let dir = tempfile::tempdir().expect("temporary project");
        let root = dir.path().canonicalize().unwrap().join(name);
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-qb", "main"]);
        git(&root, &["config", "user.email", "test@example.org"]);
        git(&root, &["config", "user.name", "Test"]);
        git(&root, &["config", "commit.gpgsign", "false"]);
        fs::write(root.join("input"), "first").unwrap();
        git(&root, &["add", "input"]);
        git(&root, &["commit", "-qm", "first"]);
        Self { dir, root }
    }

    fn invoke(&self, cwd: &Path, args: &[&str]) -> Output {
        crate::git_environment::command(env!("CARGO_BIN_EXE_warm"))
            .env("WARM_HOME", self.dir.path().join("home"))
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap()
    }

    fn warm(&self, args: &[&str]) -> String {
        success(self.invoke(&self.root, args))
    }

    fn edit(&self, branch: &str) -> PathBuf {
        PathBuf::from(self.warm(&["acquire", "-b", branch]))
    }

    fn state(&self, name: &str) -> PathBuf {
        self.root.join(".git/warm").join(name)
    }

    fn failed(&self, args: &[&str]) -> String {
        let result = self.invoke(&self.root, args);
        assert!(!result.status.success(), "command succeeded: {args:?}");
        String::from_utf8(result.stderr).expect("UTF-8 diagnostics")
    }

    fn list(&self) -> Vec<Value> {
        serde_json::from_str(&self.warm(&["pool", "list", "--json"])).expect("checkout list")
    }

    fn build(&self) -> PathBuf {
        self.warm(&["run", "--raw", "--", "pwd"]).into()
    }

    fn configure(&self, settings: &str) {
        fs::write(self.root.join("warm.json5"), settings).expect("write project settings");
        git(&self.root, &["add", "warm.json5"]);
        git(&self.root, &["commit", "-qm", "configure builds"]);
    }

    fn spawn(&self, cwd: &Path, args: &[&str]) -> std::process::Child {
        crate::git_environment::command(env!("CARGO_BIN_EXE_warm"))
            .current_dir(cwd)
            .env("WARM_HOME", self.dir.path().join("home"))
            .args(args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("start Warm")
    }

    fn queued(&self) -> Vec<Value> {
        let status: Value =
            serde_json::from_str(&self.warm(&["status", "--json"])).expect("status report");
        serde_json::from_value(status["queuedJobs"].clone()).expect("queue entries")
    }

    fn other_worktree(&self, name: &str) -> PathBuf {
        let path = self
            .dir
            .path()
            .canonicalize()
            .expect("temporary root")
            .join(name);

        git(
            &self.root,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                path.to_str().expect("UTF-8 test path"),
            ],
        );
        path
    }
}

impl Running {
    fn start(project: &Project, source: &Path) -> Self {
        let id = uuid::Uuid::new_v4();
        let gate = project.dir.path().join(format!("finish-{id}"));
        let ready = project.dir.path().join(format!("ready-{id}"));
        let child = crate::git_environment::command(env!("CARGO_BIN_EXE_warm"))
            .env("WARM_HOME", project.dir.path().join("home"))
            .current_dir(source)
            .args([
                "run",
                "--raw",
                "--",
                "sh",
                "-ec",
                r#"touch "$1"; while [ ! -f "$2" ]; do sleep .03; done"#,
                "build",
            ])
            .arg(&ready)
            .arg(&gate)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start background build");
        let running = Self { child, gate };
        wait_until(|| ready.exists());
        running
    }

    fn finish(&mut self) {
        fs::write(&self.gate, "").expect("finish background build");
        self.child.wait().expect("wait for background build");
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = fs::write(&self.gate, "");
        let _ = self.child.wait();
    }
}

fn success(result: Output) -> String {
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    String::from_utf8(result.stdout)
        .unwrap()
        .trim_end_matches('\n')
        .to_owned()
}

fn git(cwd: &Path, args: &[&str]) -> String {
    success(
        crate::git_environment::command("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap(),
    )
}

#[track_caller]
fn wait_until(ready: impl FnMut() -> bool) {
    crate::polling::wait_for(
        "the build checkout",
        Duration::from_secs(20),
        Duration::from_millis(25),
        ready,
    );
}
