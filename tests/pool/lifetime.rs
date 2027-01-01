use rustix::process::{Pid, Signal, kill_process};
use std::fs;

use super::{Project, Running};

#[test]
fn surviving_command_holds_checkout_and_machine_permit_after_cli_exits() {
    let project = Project::new("repository");
    let other = Project::new("other");
    let home = project.dir.path().join("home");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("settings.json5"), "{maxConcurrent: 1}").unwrap();

    let mut running = Running::start(&project, &project.root);
    running.child.kill().unwrap();
    running.child.wait().unwrap();

    assert!(project.warm(&["status"]).contains("building"));
    assert_eq!(project.warm(&["prune", "--dry-run"]), "");

    let result = project.invoke(&other.root, &["run", "--no-wait", "--", "true"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("No build checkout available"));

    running.finish();
    assert_eq!(
        project.warm(&["run", "--wait", "10", "--", "echo", "alive"]),
        "alive"
    );
}

#[test]
fn descendant_with_inherited_diagnostics_blocks_delivery() {
    descendant_blocks_delivery("");
}

#[test]
fn descendant_with_redirected_diagnostics_blocks_delivery() {
    descendant_blocks_delivery(" > /dev/null 2>&1");
}

#[cfg(target_os = "macos")]
#[test]
fn an_exited_group_member_allows_delivery_before_its_parent_reaps_it() {
    use rustix::process::{WaitId, WaitIdOptions, waitid};
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let project = Project::new("repository");
    let script = "echo $$; cat >/dev/null; echo built > out";
    let mut build = project
        .command(
            &project.root,
            &["run", "--raw", "--output", "out", "--", "sh", "-ec", script],
        )
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut group = String::new();
    BufReader::new(build.stdout.take().unwrap())
        .read_line(&mut group)
        .unwrap();

    let mut member = Command::new("true")
        .process_group(group.trim().parse().unwrap())
        .spawn()
        .unwrap();
    waitid(
        WaitId::Pid(Pid::from_child(&member)),
        WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
    )
    .unwrap();

    drop(build.stdin.take());
    super::wait_until(|| build.try_wait().unwrap().is_some());
    member.wait().unwrap();
    super::success(build.wait_with_output().unwrap());
    assert_eq!(fs::read(project.root.join("out")).unwrap(), b"built\n");
}

#[test]
fn termination_interrupts_command_and_releases_checkout() {
    let project = Project::new("repository");
    project.configure("{poolSize: 1}");

    let ready = project.dir.path().join("ready");
    let mut child = project.spawn(
        &project.root,
        &[
            "run",
            "--",
            "sh",
            "-ec",
            r#": > "$1"; exec sleep 60"#,
            "build",
            ready.to_str().unwrap(),
        ],
    );
    super::wait_until(|| ready.exists());

    kill_process(Pid::from_child(&child), Signal::TERM).unwrap();

    assert_eq!(child.wait().unwrap().code(), Some(143));
    assert_eq!(
        project.warm(&["run", "--no-wait", "--", "echo", "available"]),
        "available"
    );
}

#[test]
fn a_command_that_handles_cancellation_cannot_publish_its_output() {
    let project = Project::new("repository");
    let ready = project.dir.path().join("ready");
    let output = project.root.join("out");
    fs::write(&output, "previous").unwrap();
    let script = r"
        $SIG{TERM} = sub { exit 0 };
        open my $product, '>', 'out' or die $!;
        print {$product} 'cancelled';
        close $product or die $!;
        open my $ready, '>', $ARGV[0] or die $!;
        sleep 60;
    ";
    let mut child = project.spawn(
        &project.root,
        &[
            "run",
            "--output",
            "out",
            "--",
            "/usr/bin/perl",
            "-e",
            script,
            ready.to_str().unwrap(),
        ],
    );
    super::wait_until(|| ready.exists());
    kill_process(Pid::from_child(&child), Signal::TERM).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(143));
    assert_eq!(fs::read(output).unwrap(), b"previous");
}

fn descendant_blocks_delivery(redirection: &str) {
    let project = Project::new("repository");
    project.configure("{poolSize: 1}");

    let product = project.root.join("out");
    fs::write(&product, "previous").unwrap();

    let gate = tempfile::NamedTempFile::new_in(project.dir.path()).expect("create descendant gate");
    let script = format!(
        r#"
            printf new > out
            (while [ -f "$1" ]; do sleep .03; done){redirection} &
        "#
    );

    let mut child = project.spawn(
        &project.root,
        &[
            "run",
            "--output",
            "out",
            "--",
            "sh",
            "-ec",
            &script,
            "build",
            gate.path().to_str().unwrap(),
        ],
    );

    super::wait_until(|| child.try_wait().expect("check Warm status").is_some());
    let output = child.wait_with_output().expect("collect Warm diagnostics");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && error.contains("descendant is still running"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(product).unwrap(), "previous");
    assert_eq!(project.list()[0]["state"], "running");
    assert!(
        project
            .failed(&["run", "--no-wait", "--", "true"])
            .contains("No build checkout available")
    );

    gate.close().expect("release the descendant");
    assert_eq!(
        project.warm(&["run", "--wait", "10", "--", "echo", "ready"]),
        "ready"
    );
}
