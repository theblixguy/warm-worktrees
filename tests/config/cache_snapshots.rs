mod concurrent_publication;
mod profiles;
mod recovery;
mod retirement;

use super::{
    build, project,
    support::{Sample, git, git_environment, success},
};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Child, Stdio},
    time::Duration,
};

struct Pending(Child);

#[derive(Clone, Copy)]
enum BuildCheckout {
    Fresh,
    Reused,
}

impl Pending {
    fn build(repo: &Sample, command: &str, args: &[&str]) -> Self {
        Self(
            repo.cmd()
                .args(["run", "--", "sh", "-ec", command, "build"])
                .args(args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    fn complete(&mut self) {
        assert!(self.0.wait().unwrap().success());
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn saving_a_deep_cache_fits_within_a_small_file_limit() {
    let repo = project_with_cache();
    let mut path = cache(&repo);
    for _ in 0..8 {
        for sibling in 0..16 {
            fs::create_dir_all(path.join(sibling.to_string())).unwrap();
        }
        path.push("0");
    }
    put(&path, "object", "compiled");

    success(
        git_environment::command("sh")
            .current_dir(&repo.repo)
            .args([
                "-ec",
                r#"ulimit -n 64; exec "$1" cache save"#,
                "sh",
                env!("CARGO_BIN_EXE_warm"),
            ])
            .output()
            .unwrap(),
    );
    fs::remove_dir_all(cache(&repo)).unwrap();
    let edit = editing(&repo, "feature");
    let restored = edit
        .join(path.strip_prefix(&repo.repo).unwrap())
        .join("object");
    assert_eq!(fs::read(restored).unwrap(), b"compiled");
}

#[test]
fn editing_and_build_checkouts_have_independent_copies_of_the_callers_cache() {
    let repo = project_with_cache();
    put(&cache(&repo), "value", "compiled");
    symlink("value", cache(&repo).join("alias")).unwrap();

    let edit = editing(&repo, "feature");
    assert_eq!(
        fs::read_to_string(edit.join("cache/alias")).unwrap(),
        "compiled"
    );

    put(&edit, "cache/value", "editing");
    assert_eq!(build(&repo, &["cat", "cache/alias"]), "compiled");

    put(&cache(&repo), "value", "changed caller");
    assert_eq!(build(&repo, &["cat", "cache/value"]), "compiled");

    success(
        repo.cmd()
            .current_dir(&edit)
            .arg("release")
            .output()
            .unwrap(),
    );

    assert_eq!(editing(&repo, "other"), edit);
    assert_eq!(
        fs::read_to_string(edit.join("cache/value")).unwrap(),
        "editing"
    );
}

#[test]
fn concurrent_build_reads_the_last_complete_cache_while_first_build_modifies_it() {
    let repo = project_with_cache();
    publish(&repo, "ready");

    let gate = repo.root.path().join("go");
    let ready = repo.root.path().join("started");
    let mut pending = Pending::build(
        &repo,
        r#"echo unfinished > cache/result; touch "$1"; while [ ! -f "$2" ]; do sleep 0.05; done; exit 17"#,
        &[ready.to_str().unwrap(), gate.to_str().unwrap()],
    );

    wait_for(|| ready.exists());
    assert_eq!(build(&repo, &["cat", "cache/result"]), "ready");
    assert!(
        repo.warm(&["prune", "--dry-run"])
            .contains("cache-snapshots")
    );
    assert_eq!(
        fs::read_to_string(editing(&repo, "edit").join("cache/result")).unwrap(),
        "ready"
    );

    fs::write(gate, "").unwrap();
    assert_eq!(pending.0.wait().unwrap().code(), Some(17));
}

#[test]
fn acquiring_a_branch_with_a_tracked_product_preserves_its_committed_data() {
    let repo = project_with_cache();
    git(&repo.repo, &["switch", "-qc", "tracked"]);
    put(&cache(&repo), "value", "branch source");
    git(&repo.repo, &["add", "-f", "cache/value"]);
    git(
        &repo.repo,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "track product",
        ],
    );
    git(&repo.repo, &["switch", "-q", "main"]);
    put(&cache(&repo), "value", "generated");

    let worktree = PathBuf::from(repo.warm(&["acquire", "tracked"]).trim());
    assert_eq!(
        fs::read_to_string(worktree.join("cache/value")).unwrap(),
        "branch source"
    );
}

#[test]
fn edits_removals_and_directory_attributes_survive_successive_publications() {
    let repo = project_with_cache();
    let root = cache(&repo);
    put(&root, "nested/value", "111");
    put(&root, "nested/obsolete/file", "gone");
    symlink("value", root.join("nested/alias")).unwrap();
    snapshot(&repo);
    put(&root, "nested/value", "222");
    snapshot(&repo);
    put(&root, "nested/value", "333");
    fs::remove_dir_all(root.join("nested/obsolete")).unwrap();
    put(&root, "nested/obsolete", "replacement");
    fs::remove_file(root.join("nested/alias")).unwrap();
    symlink("obsolete", root.join("nested/alias")).unwrap();
    xattr::set(root.join("nested"), "user.warm.cache", b"attribute").unwrap();
    fs::set_permissions(root.join("nested"), fs::Permissions::from_mode(0o550)).unwrap();
    snapshot(&repo);
    fs::set_permissions(root.join("nested"), fs::Permissions::from_mode(0o750)).unwrap();
    fs::remove_dir_all(root).unwrap();

    let restored = editing(&repo, "reader").join("cache/nested");
    assert_eq!(
        fs::read_to_string(restored.join("alias")).unwrap(),
        "replacement"
    );
    assert_eq!(fs::read_to_string(restored.join("value")).unwrap(), "333");
    assert_eq!(
        fs::metadata(&restored).unwrap().permissions().mode() & 0o777,
        0o550
    );
    assert_eq!(
        xattr::get(&restored, "user.warm.cache").unwrap().as_deref(),
        Some(b"attribute".as_slice())
    );

    fs::set_permissions(restored, fs::Permissions::from_mode(0o750)).unwrap();
}

#[test]
fn directory_renamed_only_in_case_is_published_with_new_spelling() {
    let repo = project_with_cache();
    let root = cache(&repo);
    put(&root, "Module/product", "compiled");
    put(&root, "stable", "same");
    snapshot(&repo);
    put(&root, "number", "2");
    snapshot(&repo);
    fs::rename(root.join("Module"), root.join("module")).unwrap();
    snapshot(&repo);
    fs::remove_dir_all(root).unwrap();

    let restored = editing(&repo, "reader").join("cache");
    let names: BTreeSet<_> = fs::read_dir(&restored)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();

    assert_eq!(
        names,
        BTreeSet::from(["module".into(), "number".into(), "stable".into()])
    );
    assert_eq!(
        fs::read_to_string(restored.join("module/product")).unwrap(),
        "compiled"
    );
}

#[test]
fn replacing_a_product_releases_old_contents_without_losing_dependencies() {
    let repo = project_with_cache();
    let root = cache(&repo);
    put(&root, "product", "old");
    put(&root, "dependency", "compiled");
    fs::hard_link(root.join("product"), root.join("alias")).unwrap();
    snapshot(&repo);
    put(&root, "product", "new");
    snapshot(&repo);
    assert_eq!(
        contents(&state(&repo).join("cache-snapshots"), "product"),
        BTreeSet::from(["new".to_owned()])
    );

    fs::remove_dir_all(root).unwrap();
    let reader = editing(&repo, "reader");

    assert_eq!(
        fs::read_to_string(reader.join("cache/alias")).unwrap(),
        "new"
    );
    assert_eq!(
        fs::read_to_string(reader.join("cache/dependency")).unwrap(),
        "compiled"
    );
}

#[test]
fn fresh_checkout_can_clear_last_published_cache() {
    clear_snapshot(BuildCheckout::Fresh);
}

#[test]
fn reused_checkout_can_clear_last_published_cache() {
    clear_snapshot(BuildCheckout::Reused);
}

#[test]
fn hardlinked_products_leave_caller_and_each_checkout_independent() {
    let repo = project_with_cache();
    let root = cache(&repo);
    put(&root, "object", "one");
    fs::hard_link(root.join("object"), root.join("alias")).unwrap();
    for s in ["one", "two", "three"] {
        put(&root, "object", s);
        snapshot(&repo);
    }

    let other = repo.root.path().join("other");
    git(
        &repo.repo,
        &["worktree", "add", "--detach", other.to_str().unwrap()],
    );

    let acquire = |name| {
        PathBuf::from(
            success(
                repo.cmd()
                    .current_dir(&other)
                    .args(["acquire", "-b", name])
                    .output()
                    .unwrap(),
            )
            .trim(),
        )
    };

    put(&root, "object", "unpublished");
    let first = acquire("first");
    put(&first, "cache/object", "edit");
    let second = acquire("second");

    assert_eq!(
        fs::read_to_string(second.join("cache/alias")).unwrap(),
        "three"
    );
    assert_eq!(
        fs::read_to_string(root.join("object")).unwrap(),
        "unpublished"
    );

    fs::remove_file(root.join("alias")).unwrap();
    put(&root, "alias", "separate");
    snapshot(&repo);

    assert_eq!(
        fs::read_to_string(acquire("split").join("cache/alias")).unwrap(),
        "separate"
    );
}

fn project_with_cache() -> Sample {
    project(r#"{ copyToNewCheckouts: ["cache"], poolSize: 3 }"#)
}

fn cache(repo: &Sample) -> PathBuf {
    repo.repo.join("cache")
}

fn put(root: &Path, relative: &str, value: &str) {
    let file = root.join(relative);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, value).unwrap();
}

fn editing(repo: &Sample, branch: &str) -> PathBuf {
    PathBuf::from(repo.warm(&["acquire", "-b", branch]).trim())
}

fn checkout(repo: &Sample) -> PathBuf {
    let report: Value = serde_json::from_str(&repo.warm(&["explain", "--json"])).unwrap();
    PathBuf::from(report["checkout"].as_str().unwrap())
}

fn lock_checkout(repo: &Sample, path: &Path) {
    git(&repo.repo, &["worktree", "lock", path.to_str().unwrap()]);
}

fn unlock(repo: &Sample, path: &Path) {
    git(&repo.repo, &["worktree", "unlock", path.to_str().unwrap()]);
}

fn snapshot(repo: &Sample) {
    repo.warm(&["cache", "save"]);
}

fn publish(repo: &Sample, value: &str) -> PathBuf {
    build(
        repo,
        &[
            "sh",
            "-ec",
            "mkdir -p cache; printf %s \"$1\" > cache/result",
            "build",
            value,
        ],
    );
    checkout(repo)
}

fn state(repo: &Sample) -> PathBuf {
    repo.repo.join(".git/warm")
}

fn files_named(root: &Path, name: &str) -> Vec<PathBuf> {
    let mut result = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return result;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            result.extend(files_named(&path, name));
        } else if path.file_name().is_some_and(|s| s == name) {
            result.push(path);
        }
    }

    result
}

fn contents(root: &Path, name: &str) -> BTreeSet<String> {
    files_named(root, name)
        .iter()
        .filter_map(|p| fs::read_to_string(p).ok())
        .collect()
}

fn archives(repo: &Sample) -> BTreeSet<String> {
    contents(&state(repo).join("cache-snapshots"), "result")
}

#[track_caller]
fn wait_for(ready: impl FnMut() -> bool) {
    crate::polling::wait_for(
        "the build saving the cache",
        Duration::from_secs(20),
        Duration::from_millis(20),
        ready,
    );
}

fn hold_manifest_read_lock(repo: &Sample) -> File {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(state(repo).join("cache-manifest.lock"))
        .unwrap();
    lock.lock_shared().unwrap();
    lock
}

fn clear_snapshot(checkout: BuildCheckout) {
    let repo = project_with_cache();
    let first = publish(&repo, "obsolete");
    if matches!(checkout, BuildCheckout::Fresh) {
        lock_checkout(&repo, &first);
    }

    build(&repo, &["rm", "-r", "cache"]);
    assert!(!editing(&repo, "reader").join("cache").exists());
}
