use std::{fs, mem::DropGuard, path::Path, process::Output};

use super::{Project, Running, success, wait_until};

#[test]
fn changed_settings_while_queued_defer_preparation_until_retry() {
    let project = Project::new("repository");
    let prepared = project.dir.path().join("prepared");
    let settings = |variant| {
        serde_json::json!({
            "poolSize": 1,
            "env": {"VARIANT": variant},
            "prepare": [{
                "inputs": ["input"],
                "outputs": ["dependency"],
                "run": [
                    "sh", "-ec", r#"echo "$VARIANT" > "$1"; touch dependency"#,
                    "build", prepared,
                ],
            }],
        })
        .to_string()
    };

    project.configure("{poolSize: 1}");
    project.build();

    let config = project.root.join("warm.json5");
    fs::write(&config, settings("old")).unwrap();

    let args = ["run", "--", "printenv", "VARIANT"];
    let result = run_with_queued_change(&project, &project.root, &args, || {
        fs::write(&config, settings("new")).unwrap();
    });

    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("settings changed"));
    assert!(!prepared.exists());
    assert_eq!(project.warm(&args), "new");
    assert_eq!(fs::read_to_string(prepared).unwrap(), "new\n");
}

#[test]
fn redirected_source_checkout_refuses_queued_build() {
    let project = Project::new("repository");
    project.configure("{poolSize: 1}");

    let source = project.other_worktree("feature");
    success(project.invoke(&source, &["run", "--", "true"]));

    let other = Project::new("other");
    let marker = project.dir.path().join("ran");
    let redirect = project.dir.path().join("redirect");
    let gitdir = other.root.join(".git");
    fs::write(&redirect, format!("gitdir: {}\n", gitdir.display())).unwrap();

    let args = ["run", "--", "touch", marker.to_str().unwrap()];
    let result = run_with_queued_change(&project, &source, &args, || {
        fs::rename(redirect, source.join(".git")).unwrap();
    });

    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("managed worktree"));
    assert!(!marker.exists());
}

#[test]
fn killing_queued_caller_makes_room_for_next_request() {
    let project = Project::new("repository");
    project.configure("{poolSize: 1}");

    let mut running = Running::start(&project, &project.root);
    let child_command = ["echo", "queued-command", "two words", ""];
    let mut args = vec!["run", "--"];
    args.extend(child_command);

    let mut queued = project.spawn(&project.root, &args);
    wait_until(|| project.queued().len() == 1);

    let jobs = project.queued();
    assert_eq!(jobs[0]["source"], serde_json::json!(project.root));
    assert_eq!(jobs[0]["command"], serde_json::json!(child_command));

    queued.kill().unwrap();
    queued.wait().unwrap();

    assert_eq!(
        project.warm(&[
            "run",
            "--pool-size",
            "2",
            "--no-wait",
            "--",
            "echo",
            "second"
        ]),
        "second"
    );

    running.finish();
    assert_eq!(project.warm(&["run", "--", "echo", "next"]), "next");
}

#[test]
fn removing_a_queued_output_preserves_only_explicit_requests() {
    for explicit in [false, true] {
        let project = Project::new("repository");
        project.configure("{poolSize: 1}");
        project.build();
        let config = project.root.join("warm.json5");
        fs::write(&config, "{poolSize: 1, outputs: ['product']}").unwrap();

        let mut args = vec!["run"];
        if explicit {
            args.extend(["--output", "product"]);
        }
        args.extend(["--", "sh", "-c", "echo started; echo built > product"]);
        let result = run_with_queued_change(&project, &project.root, &args, || {
            fs::write(config, "{poolSize: 1}").unwrap();
        });

        let product = project.root.join("product");
        if explicit {
            success(result);
            assert_eq!(fs::read_to_string(product).unwrap(), "built\n");
        } else {
            assert!(!result.status.success());
            assert!(String::from_utf8_lossy(&result.stderr).contains("settings changed"));
            assert!(!String::from_utf8_lossy(&result.stdout).contains("started"));
            assert!(!product.exists());
        }
    }
}

#[track_caller]
fn run_with_queued_change(
    project: &Project,
    source: &Path,
    args: &[&str],
    change: impl FnOnce(),
) -> Output {
    let lock = fs::File::open(project.state("build-1.lock")).unwrap();
    lock.lock().unwrap();
    let mut child = DropGuard::new(project.spawn(source, args), |mut child| {
        let _ = child.kill();
        let _ = child.wait();
    });

    wait_until(|| matches!(&project.queued()[..], [job] if job["pid"] == child.id()));
    change();
    drop(lock);

    wait_until(|| child.try_wait().unwrap().is_some());
    DropGuard::dismiss(child).wait_with_output().unwrap()
}
