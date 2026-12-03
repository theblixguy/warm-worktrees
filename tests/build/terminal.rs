use super::support::{Sample, git_environment, success};
use std::io::Write;
use std::process::{Output, Stdio};

#[test]
fn raw_build_inherits_the_terminal() {
    let sample = Sample::new(&[]);
    let output = run_in_terminal(
        &sample,
        &[
            "run",
            "--raw",
            "--",
            "sh",
            "-ec",
            "test -t 1 && test -t 2 && echo tty-attached",
        ],
        "",
    );
    assert!(success(output).contains("tty-attached"));
}

#[test]
fn interactive_watcher_reads_terminal_and_handles_ctrl_c() {
    let sample = Sample::new(&[]);
    let watcher = r#"
        trap 'echo stopped; exit 23' INT
        echo ready
        read -r line
        echo "received $line"
        while :; do sleep 1; done
    "#;

    let output = run_in_terminal(
        &sample,
        &["run", "--in-place", "--", "sh", "-c", watcher],
        r#"
            expect -exact "ready"
            send -- "edit\r"
            expect -exact "received edit"
            send -- "\003"
            expect -exact "stopped"
        "#,
    );
    assert_eq!(
        output.status.code(),
        Some(23),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

fn run_in_terminal(sample: &Sample, args: &[&str], interaction: &str) -> Output {
    let mut child = git_environment::command("expect")
        .current_dir(&sample.repo)
        .env("WARM_HOME", sample.root.path().join("machine"))
        .args(["-f", "-", env!("CARGO_BIN_EXE_warm")])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        "set timeout 10
         spawn -noecho {{*}}$argv
         expect_before timeout {{exit 1}} eof {{exit 1}}
         {interaction}
         expect_before -i $spawn_id
         expect {{
             eof {{}}
             timeout {{exit 1}}
         }}
         exit [lindex [wait] 3]"
    )
    .unwrap();
    child.wait_with_output().unwrap()
}
