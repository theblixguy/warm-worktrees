//! Interrupted exports from the previous release are recovered through the CLI.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::UNIX_EPOCH;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

struct Export {
    temp: TempDir,
    root: PathBuf,
    journal: PathBuf,
    dir: PathBuf,
    tx: Value,
}

impl Export {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("create isolated export");
        let root = temp
            .path()
            .canonicalize()
            .expect("resolve export directory")
            .join("source");
        fs::create_dir(&root).expect("create source");
        let git = |args: &[&str]| {
            let result = crate::git_environment::command("git")
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(&root)
                .output()
                .expect("run git");

            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );

            String::from_utf8(result.stdout)
                .expect("read git output")
                .trim_end()
                .to_owned()
        };
        git(&["init", "-qb", "main"]);
        git(&["commit", "--allow-empty", "-qm", "first"]);

        let revision = git(&["rev-parse", "HEAD"]);
        let journal = root.join(".git/warm/export.json");
        fs::create_dir(journal.parent().expect("journal parent")).expect("create state");
        let id = "6d9cf65f-f608-4b48-adea-7dd3ea349e60";
        let dir = root.join(format!(".warm-export-{id}-0"));
        fs::create_dir_all(dir.join("publishing")).expect("create publishing state");
        let tx = json!({
            "id": id,
            "source": root,
            "buildRevision": revision,
            "purpose": "build-outputs",
            "committed": false,
            "products": [{"name": "out", "before": "absent", "after": file_version(b"new")}]
        });

        let export = Self {
            temp,
            root,
            journal,
            dir,
            tx,
        };
        export.save();
        export
    }

    fn save(&self) {
        fs::write(
            &self.journal,
            serde_json::to_vec(&self.tx).expect("encode journal"),
        )
        .expect("write journal");
    }

    fn previous(&mut self) {
        fs::write(self.dir.join("previous"), "previous").expect("create backup");
        self.tx["products"][0]["before"] = json!(file_version(b"previous"));
        self.save();
    }

    fn status(&self) -> Output {
        crate::git_environment::command(env!("CARGO_BIN_EXE_warm"))
            .arg("status")
            .env("WARM_HOME", self.temp.path().join("home"))
            .current_dir(&self.root)
            .output()
            .expect("run recovery")
    }

    fn file(&self, path: &Path) {
        fs::write(path, b"new").expect("write published product");
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).expect("set mode");
        self.record("product", path);
    }

    fn directory(&mut self, path: &Path) {
        make_directory(path);
        let mut hash = Sha256::new();
        for name in ["value", "🐈", "\u{e000}"] {
            hash.update(
                serde_json::to_vec(&[name, &file_version(b"new")]).expect("encode child version"),
            );
        }
        self.tx["products"][0]["after"] =
            json!(format!("directory:493:{}", hex::encode(hash.finalize())));
        self.save();
        self.record("product", path);
    }

    fn record(&self, name: &str, path: &Path) {
        let info = fs::symlink_metadata(path).expect("read identity");
        let nanos = info
            .created()
            .expect("birth time")
            .duration_since(UNIX_EPOCH)
            .expect("post-epoch time")
            .as_nanos();
        let id = format!("{}:{}:{nanos}", info.dev(), info.ino());
        fs::write(
            self.dir.join(format!("publishing/{name}.json")),
            serde_json::to_vec(&id).expect("encode identity"),
        )
        .expect("save identity");
    }
}

#[test]
fn recovery_preserves_an_unverified_empty_directory_until_moved_aside() {
    let mut export = Export::new();
    export.previous();

    let out = export.root.join("out");
    fs::create_dir(&out).unwrap();
    fs::create_dir(export.dir.join("product")).unwrap();
    for _ in 0..2 {
        let status = export.status();
        assert!(!status.status.success());
        assert!(String::from_utf8_lossy(&status.stderr).contains("aside"));
        assert_eq!(fs::read(export.dir.join("previous")).unwrap(), b"previous");
    }

    fs::rename(&out, export.root.join("saved")).unwrap();
    assert_success(&export.status());

    assert_eq!(fs::read(out).unwrap(), b"previous");
    assert!(!export.journal.exists());
}

#[test]
fn recovery_restores_prior_output_after_recorded_directory_reservation() {
    let mut export = Export::new();
    export.previous();

    let out = export.root.join("out");
    fs::create_dir(&out).unwrap();
    fs::create_dir(export.dir.join("product")).unwrap();
    export.record("directory", &out);
    assert_success(&export.status());

    assert_eq!(fs::read(out).unwrap(), b"previous");
    assert!(!export.dir.exists());
}

#[test]
fn recovery_rolls_back_a_file_interrupted_between_link_and_unlink() {
    let export = Export::new();
    let stage = export.dir.join("product");
    let out = export.root.join("out");
    export.file(&stage);
    fs::hard_link(stage, &out).unwrap();
    assert_success(&export.status());

    assert!(!out.exists());
    assert!(!export.journal.exists());

    assert_success(&export.status());
}

#[test]
fn recovery_rejects_invalid_versions_before_touching_the_publication() {
    let mut export = Export::new();
    export.previous();

    let out = export.root.join("out");
    export.file(&out);
    for invalid in [
        "missing".into(),
        file_version(b"new").replace(":420:", ":0420:"),
    ] {
        export.tx["products"][0]["after"] = json!(invalid);
        export.save();

        assert!(!export.status().status.success());
        assert_eq!(fs::read(&out).unwrap(), b"new");
        assert_eq!(fs::read(export.dir.join("previous")).unwrap(), b"previous");
    }

    export.tx["products"][0]["after"] = json!(file_version(b"new"));
    export.save();
    assert_success(&export.status());

    assert_eq!(fs::read(out).unwrap(), b"previous");
}

#[test]
fn recovery_preserves_an_independent_product_with_identical_contents() {
    let mut export = Export::new();
    let out = export.root.join("out");
    export.directory(&out);
    fs::rename(&out, export.root.join("displaced")).unwrap();
    make_directory(&out);
    assert_success(&export.status());

    assert_eq!(fs::read(out.join("value")).unwrap(), b"new");
}

#[test]
fn recovery_preserves_edits_to_withdrawn_products_across_retries() {
    let mut export = Export::new();
    export.previous();

    let path = export.dir.join("withdrawn");
    export.directory(&path);
    fs::write(path.join("value"), b"newer").unwrap();

    assert!(!export.status().status.success());
    assert_eq!(fs::read(path.join("value")).unwrap(), b"newer");

    fs::rename(path, export.root.join("saved")).unwrap();
    assert_success(&export.status());

    assert_eq!(fs::read(export.root.join("out")).unwrap(), b"previous");
}

#[test]
fn recovery_without_the_original_revision_preserves_displaced_source_edits() {
    let mut export = Export::new();
    export.previous();
    export.tx["purpose"] = json!("source-edits");
    export.tx["buildRevision"] = json!("1234567890abcdef1234567890abcdef12345678");
    export.save();

    assert!(!export.status().status.success());
    assert_eq!(fs::read(export.dir.join("previous")).unwrap(), b"previous");
}

#[test]
fn recovery_preserves_a_newer_directory_until_the_caller_moves_it() {
    let mut export = Export::new();
    export.previous();

    let out = export.root.join("out");
    fs::create_dir(&out).unwrap();
    fs::create_dir(export.dir.join("product")).unwrap();
    export.record("directory", &out);
    fs::write(out.join("edit"), b"caller").unwrap();

    let blocked = export.status();
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("aside"));
    assert_eq!(fs::read(out.join("edit")).unwrap(), b"caller");

    fs::rename(&out, export.root.join("saved")).unwrap();
    assert_success(&export.status());

    assert_eq!(fs::read(out).unwrap(), b"previous");
    assert_eq!(fs::read(export.root.join("saved/edit")).unwrap(), b"caller");
}

#[test]
fn recovery_of_tracked_source_edits_preserves_the_index() {
    let mut export = Export::new();
    let path = export.root.join("input");
    fs::write(&path, b"staged").unwrap();
    assert_success(
        &crate::git_environment::command("git")
            .current_dir(&export.root)
            .args(["add", "input"])
            .output()
            .unwrap(),
    );
    export.file(&path);
    fs::write(export.dir.join("previous"), b"unstaged").unwrap();
    export.tx["purpose"] = json!("source-edits");
    export.tx["products"][0]["before"] = json!(file_version(b"unstaged"));
    export.tx["products"][0]["name"] = json!("input");
    export.save();
    assert_success(&export.status());
    assert_eq!(fs::read(path).unwrap(), b"unstaged");

    let staged = crate::git_environment::command("git")
        .current_dir(export.root)
        .args(["show", ":input"])
        .output()
        .unwrap();
    assert_success(&staged);
    assert_eq!(staged.stdout, b"staged");
}

#[test]
fn recovery_rolls_back_a_published_directory() {
    let mut export = Export::new();
    let out = export.root.join("out");
    export.directory(&out);
    assert_success(&export.status());

    assert!(!out.exists());
    assert!(!export.journal.exists());

    assert_success(&export.status());
}

fn make_directory(path: &Path) {
    fs::create_dir(path).expect("create directory product");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .expect("set product directory mode");
    for name in ["value", "\u{e000}", "🐈"] {
        let child = path.join(name);
        fs::write(&child, b"new").expect("write product file");
        fs::set_permissions(child, fs::Permissions::from_mode(0o644))
            .expect("set product file mode");
    }
}

fn file_version(contents: &[u8]) -> String {
    format!("file:420:{}", hex::encode(Sha256::digest(contents)))
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
