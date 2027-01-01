use std::fs;
use std::path::PathBuf;

use serde_json::Value;

use super::{Project, Running, success, wait_until};

#[test]
fn allocation_marks_checkout_busy_before_job_record_exists() {
    let project = Project::new("repository");
    project.build();

    let lock = fs::File::open(project.state("build-1.lock")).unwrap();
    lock.lock().unwrap();

    let rows = project.list();
    assert_eq!(rows[0]["state"], "allocating");
    assert_eq!(
        rows[0]["job"],
        serde_json::json!({"source": "allocating", "command": []})
    );
    assert_eq!(
        project.warm(&["pool", "prune", "--keep", "0", "--dry-run"]),
        ""
    );

    drop(lock);
    assert_eq!(project.list()[0]["state"], "idle");
}

#[test]
fn repository_can_use_four_machine_permits_and_queue_other_worktrees() {
    let project = Project::new("repository");
    project.configure("{outputs: ['out']}");
    project.warm(&["doctor"]);
    fs::write(
        project.dir.path().join("home/settings.json5"),
        "{maxConcurrent: 4}",
    )
    .unwrap();

    let gates = project.dir.path().join("events");
    let finish = project.dir.path().join("continue");

    fs::create_dir(&gates).unwrap();
    let mut builds = Vec::new();

    for i in 0..10 {
        let worktree = project.other_worktree(&format!("tree-{i}"));
        fs::write(worktree.join("input"), i.to_string()).unwrap();

        let command = r#"
            set -eu
            mkdir busy
            trap 'rmdir busy' EXIT
            touch "$1/$(cat input)"
            i=0
            while [ ! -f "$2" ] && [ "$i" -lt 600 ]; do
                sleep .05
                i=$((i+1))
            done
            mkdir -p out
            cp input out/result
        "#;

        let build = project.spawn(
            &worktree,
            &[
                "run",
                "--",
                "sh",
                "-ec",
                command,
                "build",
                gates.to_str().unwrap(),
                finish.to_str().unwrap(),
            ],
        );
        builds.push((worktree, build));
    }

    wait_until(|| fs::read_dir(&gates).unwrap().count() == 4 && project.queued().len() == 6);

    let status: Value = serde_json::from_str(&project.warm(&["status", "--json"])).unwrap();

    assert_eq!(status["machine"]["jobs"].as_array().unwrap().len(), 4);
    assert_eq!(project.warm(&["prune", "--dry-run"]), "");
    assert_eq!(
        PathBuf::from(project.warm(&["run", "--in-place", "--", "pwd"])),
        project.root
    );

    fs::write(&finish, "").unwrap();
    for (i, (worktree, child)) in builds.into_iter().enumerate() {
        success(child.wait_with_output().unwrap());
        assert_eq!(
            fs::read_to_string(worktree.join("out/result")).unwrap(),
            i.to_string()
        );
    }
}

#[test]
fn machine_limit_applies_across_repositories_and_names_holder() {
    let project = Project::new("repository");
    let other = Project::new("other");
    let home = project.dir.path().join("home");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("settings.json5"), "{maxConcurrent: 1}").unwrap();

    let mut running = Running::start(&project, &project.root);
    let report: Value =
        serde_json::from_str(&success(project.invoke(&other.root, &["status", "--json"]))).unwrap();

    assert_eq!(
        report["machine"]["jobs"][0]["source"],
        serde_json::json!(project.root)
    );

    let status = success(project.invoke(&other.root, &["status"]));
    assert!(status.contains(project.root.to_str().unwrap()), "{status}");
    assert!(
        !status.contains("No managed worktrees or builds"),
        "{status}"
    );

    let holder = project.root.to_str().unwrap();
    for args in [
        &["run", "--no-wait", "--pool-size", "4", "--", "true"][..],
        &["run", "--wait", "0.12", "--", "true"],
    ] {
        let result = project.invoke(&other.root, args);
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success());
        assert!(
            error.lines().next_back().is_some_and(|line| {
                line.contains("No build checkout available") && line.contains(holder)
            }),
            "{error}"
        );
    }

    running.finish();
    assert_eq!(
        success(project.invoke(&other.root, &["run", "--no-wait", "--", "cat", "input"])),
        "first"
    );
}

#[test]
fn another_build_can_reserve_while_git_creates_a_checkout() {
    use std::{env, os::unix::fs::PermissionsExt};

    let project = Project::new("repository");
    let shim = project.dir.path().join("git");
    let ready = project.dir.path().join("ready");
    let gate = project.dir.path().join("continue");

    fs::write(
        &shim,
        r#"#!/bin/sh
for arg do
    if [ "$arg" = "--no-checkout" ]; then
        touch "$READY"
        while [ ! -e "$GATE" ]; do sleep .02; done
        break
    fi
done
PATH="$TEST_TOOL_PATH" exec git "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();

    let inherited = env::var_os("PATH").unwrap();
    let path = env::join_paths(
        std::iter::once(project.dir.path().to_owned()).chain(env::split_paths(&inherited)),
    )
    .unwrap();
    let child = crate::git_environment::command(env!("CARGO_BIN_EXE_warm"))
        .current_dir(&project.root)
        .env("PATH", path)
        .env("TEST_TOOL_PATH", inherited)
        .env("READY", &ready)
        .env("GATE", &gate)
        .env("WARM_HOME", project.dir.path().join("home"))
        .args(["run", "--", "true"])
        .spawn()
        .unwrap();
    let _first = Running { child, gate };
    wait_until(|| ready.exists());

    assert_eq!(
        project.warm(&["run", "--no-wait", "--", "cat", "input"]),
        "first"
    );
}

#[test]
fn lowering_the_machine_limit_counts_builds_above_the_new_limit() {
    let project = Project::new("repository");
    let home = project.dir.path().join("home");
    fs::create_dir(&home).unwrap();
    let settings = home.join("settings.json5");
    fs::write(&settings, "{maxConcurrent: 3}").unwrap();
    let mut first = Running::start(&project, &project.root);
    let mut second = Running::start(&project, &project.root);
    let mut third = Running::start(&project, &project.root);

    let args = ["run", "--pool-size", "4", "--no-wait", "--", "cat", "input"];
    let assert_blocked = || {
        let error = project.failed(&args);
        let holder = format!("Waiting on {}", project.root.display());
        assert!(error.contains(&holder), "{error}");
    };
    assert_blocked();

    fs::write(&settings, "{maxConcurrent: 1}").unwrap();
    first.finish();
    assert_blocked();
    second.finish();
    assert_blocked();
    third.finish();
    assert_eq!(project.warm(&args), "first");
}

#[test]
fn raising_the_machine_limit_releases_a_queued_build() {
    let project = Project::new("repository");
    let home = project.dir.path().join("home");
    fs::create_dir(&home).unwrap();
    let settings = home.join("settings.json5");
    fs::write(&settings, "{maxConcurrent: 1}").unwrap();
    let mut running = Running::start(&project, &project.root);

    let notice = project.dir.path().join("waiting");
    let mut queued = project
        .command(
            &project.root,
            &["run", "--pool-size", "2", "--", "cat", "input"],
        )
        .stderr(fs::File::create(&notice).unwrap())
        .spawn()
        .unwrap();
    // A ticket can appear before the first attempt to acquire a permit.
    wait_until(|| {
        assert!(
            queued.try_wait().unwrap().is_none(),
            "build exited before the limit changed"
        );
        fs::read_to_string(&notice)
            .unwrap()
            .contains(project.root.to_str().unwrap())
    });
    let jobs = project.queued();
    assert!(
        matches!(&jobs[..], [job] if job["pid"] == queued.id()),
        "{jobs:?}"
    );

    let replacement = home.join("changed.json5");
    fs::write(&replacement, "{maxConcurrent: 2}").unwrap();
    fs::rename(replacement, settings).unwrap();
    wait_until(|| queued.try_wait().unwrap().is_some());
    assert_eq!(success(queued.wait_with_output().unwrap()), "first");
    assert_eq!(
        running.child.try_wait().unwrap(),
        None,
        "the original build exited before the queued build finished"
    );
}
