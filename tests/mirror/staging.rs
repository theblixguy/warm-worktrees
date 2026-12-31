use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::Duration;

use super::project::{Project, success};

struct BlockedExport {
    project: Project,
    child: Child,
    lock: Option<File>,
    output: PathBuf,
    staging: PathBuf,
}

impl BlockedExport {
    fn new() -> Self {
        let project = Project::new();
        let output = project.root.join("out/value");

        fs::create_dir(project.root.join("out")).expect("make previous product");
        fs::write(&output, "previous").expect("write previous product");

        let child = project
            .command()
            .args([
                "run",
                "--output",
                "out",
                "--",
                "sh",
                "-ec",
                r#"
            mkdir -p out
            printf built > out/value
            touch "$1/ready"
            while [ ! -f "$1/finish" ]; do sleep .01; done
        "#,
                "build",
            ])
            .arg(project.temp.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start build");

        let staging = project.root.join(".git/warm/build-1.output-staging");
        let mut blocked = Self {
            project,
            child,
            lock: None,
            output,
            staging,
        };
        wait(|| blocked.project.temp.path().join("ready").is_file());
        let lock = File::open(blocked.project.root.join(".git/warm/pool.lock"))
            .expect("open repository lock");
        lock.lock().expect("take repository lock");
        blocked.lock = Some(lock);
        fs::write(blocked.project.temp.path().join("finish"), "").expect("release build command");
        wait(|| staged_value(&blocked.staging).is_some());
        blocked
    }

    fn interrupt(&mut self) {
        self.child.kill().expect("interrupt blocked export");
        self.child.wait().expect("wait for interrupted export");
        self.lock.take();

        assert_eq!(
            fs::read(&self.output).expect("read previous output"),
            b"previous"
        );
    }
}

impl Drop for BlockedExport {
    fn drop(&mut self) {
        let _ = fs::write(self.project.temp.path().join("finish"), "");
        let _ = self.child.kill();
        self.lock.take();
        let _ = self.child.wait();
    }
}

#[test]
fn reuse_clears_an_interrupted_directory_export() {
    let mut export = BlockedExport::new();
    export.interrupt();
    success(&export.project.build(
        &["--output", "out"],
        "mkdir -p out; printf recovered > out/value",
    ));

    assert_eq!(fs::read(&export.output).unwrap(), b"recovered");
    assert!(!export.staging.exists());
}

#[test]
fn pruning_clears_an_interrupted_directory_export() {
    let mut export = BlockedExport::new();
    export.interrupt();
    success(&export.project.warm(&["pool", "prune", "--keep", "0"]));
    assert_eq!(fs::read(&export.output).unwrap(), b"previous");
    assert!(!export.staging.exists());
}

#[test]
fn source_edit_after_staging_survives_directory_publication() {
    let mut export = BlockedExport::new();
    fs::write(&export.output, b"caller").unwrap();
    export.lock.take();

    let result = export.child.wait().unwrap();
    assert!(!result.success());
    assert_eq!(fs::read(&export.output).unwrap(), b"caller");
    assert!(!export.staging.exists());
}

#[test]
fn corrupt_staged_output_cannot_replace_the_previous_product() {
    let mut export = BlockedExport::new();
    let staged = staged_value(&export.staging).expect("locate staged product");
    let modified = fs::metadata(&staged).unwrap().modified().unwrap();
    fs::write(&staged, b"wrong").unwrap();
    fs::set_times(&staged, fs::FileTimes::new().set_modified(modified)).unwrap();
    export.lock.take();

    let stderr = std::io::read_to_string(export.child.stderr.take().unwrap()).unwrap();
    assert!(!export.child.wait().unwrap().success());
    assert!(stderr.contains("changed while exporting: out"), "{stderr}");
    assert_eq!(fs::read(&export.output).unwrap(), b"previous");
    assert!(!export.staging.exists());
    assert!(!export.project.root.join(".git/warm/export.json").exists());
}

fn staged_value(staging: &Path) -> Option<PathBuf> {
    fs::read_dir(staging)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("0/value"))
        .find(|path| fs::read(path).is_ok_and(|value| value == b"built"))
}

#[track_caller]
fn wait(ready: impl FnMut() -> bool) {
    crate::polling::wait_for(
        "the export",
        Duration::from_secs(15),
        Duration::from_millis(10),
        ready,
    );
}

#[test]
fn termination_while_waiting_to_publish_keeps_previous_outputs() {
    let mut export = BlockedExport::new();
    let pid = rustix::process::Pid::from_child(&export.child);
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
    wait(|| export.child.try_wait().unwrap().is_some());
    assert_eq!(export.child.wait().unwrap().code(), Some(143));
    export.lock.take();
    assert_eq!(fs::read(&export.output).unwrap(), b"previous");

    success(&export.project.build(
        &["--output", "out"],
        "mkdir -p out; printf next > out/value",
    ));
    assert_eq!(fs::read(&export.output).unwrap(), b"next");
    assert!(!export.staging.exists());
}
