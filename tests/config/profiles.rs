mod caches;
mod matching;

use crate::project;
use crate::support::{git, success};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

#[test]
fn a_json5_profile_shares_cache_between_worktrees_and_preserves_explicit_arguments() {
    let repo = project(
        r#"{
            profiles: [
                {
                    executable: "pack",
                    caches: [{ directory: ".cache", addOption: "--cache" }]
                }
            ]
        }"#,
    );
    let tool = repo.root.path().join("pack");
    executable(
        &tool,
        r#"case "$1" in --cache) dir=$2; shift 2 ;; --cache=*) dir=${1#--cache=}; shift ;; esac
if test -f "$dir/input"; then echo hit; else echo miss; fi
mkdir -p "$dir"; cp input "$dir/input"; printf '<%s>\n' "$@""#,
    );

    let sibling = repo.root.path().join("sibling");
    git(
        &repo.repo,
        &["worktree", "add", "--detach", sibling.to_str().unwrap()],
    );

    let run = |worktree: &Path, flags: &[&str]| {
        success(
            repo.cmd()
                .current_dir(worktree)
                .args(["run", "--", tool.to_str().unwrap()])
                .args(flags)
                .args(["--", "--cache", "literal space", "$HOME", ""])
                .output()
                .unwrap(),
        )
    };

    let literal = "<-->\n<--cache>\n<literal space>\n<$HOME>\n<>\n";
    assert_eq!(run(&repo.repo, &[]), format!("miss\n{literal}"));
    assert_eq!(run(&sibling, &[]), format!("hit\n{literal}"));
    assert_eq!(
        run(&repo.repo, &["--cache=custom cache"]),
        format!("miss\n{literal}")
    );
    assert_eq!(
        run(&sibling, &["--cache", "custom cache"]),
        format!("hit\n{literal}")
    );
}

#[test]
fn installed_profiles_can_be_replaced_by_a_project_profile() {
    let repo = project("{}");
    let packed = repo.root.path().join("warm");
    success(
        std::process::Command::new("cp")
            .arg(env!("CARGO_BIN_EXE_warm"))
            .arg(&packed)
            .output()
            .unwrap(),
    );
    let tool = repo.root.path().join("xcodebuild");
    executable(&tool, "printf '<%s>\\n' \"$@\"");
    let run = || {
        success(
            std::process::Command::new(&packed)
                .current_dir(&repo.repo)
                .env("WARM_HOME", repo.root.path().join("machine"))
                .args(["run", "--", tool.to_str().unwrap(), "-scheme", "Demo"])
                .output()
                .unwrap(),
        )
    };
    assert!(run().starts_with("<-derivedDataPath>\n<DerivedData>\n"));

    fs::write(
        repo.repo.join("warm.json5"),
        r#"{
            profiles: [
                {
                    executable: "xcodebuild",
                    caches: [{ directory: "local", addOption: "--local-cache" }]
                }
            ]
        }"#,
    )
    .unwrap();
    assert!(run().starts_with("<--local-cache>\n<local>\n"));

    fs::create_dir(repo.repo.join("local")).unwrap();
    fs::write(repo.repo.join("local/input"), "protected").unwrap();
    git(&repo.repo, &["add", "local/input"]);

    assert_eq!(run(), "<-scheme>\n<Demo>\n");
}

#[test]
fn editing_worktrees_keep_retained_files_when_policy_changes() {
    let repo = project(r#"{ retain: ["cache"] }"#);
    let idle = PathBuf::from(repo.warm(&["acquire", "-b", "old-policy"]).trim());
    fs::create_dir(idle.join("cache")).unwrap();
    fs::write(idle.join("cache/artifact"), "keep").unwrap();
    success(
        repo.cmd()
            .current_dir(&idle)
            .arg("release")
            .output()
            .unwrap(),
    );
    fs::write(
        repo.repo.join("warm.json5"),
        r#"{ resetOnRevisionChange: ["cache"] }"#,
    )
    .unwrap();
    git(
        &repo.repo,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qam",
            "Change retention",
        ],
    );

    let next = PathBuf::from(repo.warm(&["acquire", "-b", "new-policy"]).trim());
    assert_ne!(next, idle);
    assert!(!next.join("cache").exists());
    assert_eq!(
        fs::read_to_string(idle.join("cache/artifact")).unwrap(),
        "keep"
    );
}

#[test]
fn only_warm_json5_controls_whether_a_build_can_start() {
    let repo = project("invalid]");
    let signal = repo.root.path().join("launched");
    let args = ["run", "--", "touch", signal.to_str().unwrap()];
    let failed = repo.cmd().args(args).output().unwrap();

    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("warm.json5"));
    assert!(!signal.exists());

    fs::rename(repo.repo.join("warm.json5"), repo.repo.join("warm.json")).unwrap();
    repo.warm(&args);

    assert!(signal.exists());
}

fn executable(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
