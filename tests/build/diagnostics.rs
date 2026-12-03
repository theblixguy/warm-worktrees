use super::{
    latest,
    support::{self, Sample},
};
use std::{
    fs,
    process::{Command, Stdio},
};

#[test]
fn failed_diagnostic_output_reaches_history_and_releases_checkout() {
    let sample = Sample::new(&[("input", "original"), ("warm.json5", "{poolSize:1}")]);
    let read_only = fs::File::open(sample.repo.join("input")).unwrap();
    let result = sample
        .cmd()
        .args(["run", "--", "sh", "-c", "echo building; exec sleep 3"])
        .stdout(Stdio::from(read_only))
        .output()
        .unwrap();

    assert_eq!(result.status.code(), Some(1));
    assert!(
        latest(&sample)["failure"]
            .as_str()
            .unwrap()
            .contains("EBADF")
    );
    assert_eq!(
        sample.warm(&["run", "--no-wait", "--", "echo", "ready"]),
        "ready\n"
    );
}

#[test]
fn diagnostics_rewrite_only_complete_source_paths() {
    let sample = Sample::new(&[("Source Files/input file.c", "#error input_failed\n")]);
    let script = r#"
        printf '#error generated_failed\n' > 'Source Files/input file.c generated.c'
        clang -fsyntax-only "$PWD/Source Files/input file.c" "$PWD/Source Files/input file.c generated.c" 2>&1 || true
        echo "$PWD-sibling/Source Files/input file.c"
        echo "/unrelated$PWD/Source Files/input file.c"
    "#;
    let output = sample.warm(&["run", "--", "sh", "-ec", script]);
    let report = latest(&sample);
    let checkout = report["checkout"].as_str().unwrap();

    assert!(output.contains(&format!(
        "{}/Source Files/input file.c:1:2:",
        sample.repo.display()
    )));
    assert!(output.contains(&format!(
        "{checkout}/Source Files/input file.c generated.c:1:2:"
    )));
    assert!(output.contains(&format!("{checkout}-sibling/")));
    assert!(output.contains(&format!("/unrelated{checkout}/")));
    assert!(
        fs::read_to_string(report["log"].as_str().unwrap())
            .unwrap()
            .contains(&format!("{checkout}/Source Files/input file.c:1:2:"))
    );
}

#[test]
fn split_reads_preserve_long_unicode_lines_and_an_unterminated_tail() {
    let sample = Sample::new(&[("input", "file")]);
    let prefix = "文".repeat(90_000);
    fs::write(sample.repo.join("prefix"), &prefix).unwrap();

    let output = sample.warm(&[
        "run",
        "--",
        "sh",
        "-ec",
        r#"cat prefix; printf ' %s/input:1: note\nlast line' "$PWD""#,
    ]);

    assert_eq!(
        output,
        format!(
            "{prefix} {}/input:1: note\nlast line",
            sample.repo.display()
        )
    );

    let report = latest(&sample);
    assert_eq!(
        fs::read_to_string(report["log"].as_str().unwrap()).unwrap(),
        format!(
            "{prefix} {}/input:1: note\nlast line",
            report["checkout"].as_str().unwrap()
        )
    );
}

#[test]
fn a_full_build_log_stops_the_child_and_releases_the_checkout() {
    let sample = Sample::new(&[("warm.json5", "{poolSize: 1}")]);
    sample.warm(&["run", "--", "true"]);

    let pid_file = sample.root.path().join("child.pid");
    let finished = sample.root.path().join("finished");
    let build = r#"
        open(my $pid, ">", $ARGV[0]) or die $!;
        print {$pid} $$;
        close($pid) or die $!;
        $SIG{PIPE} = "IGNORE";
        print STDOUT "x" x 262144;
        sleep 5;
        open(my $finished, ">", $ARGV[1]) or die $!;
    "#;

    let failed = support::git_environment::command("/bin/sh")
        .current_dir(&sample.repo)
        .env("WARM_HOME", sample.root.path().join("machine"))
        .args(["-c", r#"trap '' XFSZ; ulimit -f 128; exec "$@""#, "limited"])
        .arg(env!("CARGO_BIN_EXE_warm"))
        .args(["run", "--", "/usr/bin/perl", "-e", build])
        .arg(&pid_file)
        .arg(&finished)
        .stdout(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(1));

    let report = latest(&sample);
    assert!(
        report["failure"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("file too large"),
        "{report}"
    );

    let pid = fs::read_to_string(pid_file).unwrap();
    let probe = Command::new("/bin/kill")
        .args(["-0", pid.trim()])
        .output()
        .unwrap();

    assert!(
        !probe.status.success(),
        "child {pid} survived the log write error"
    );
    assert!(
        !finished.exists(),
        "the child completed after the log was full"
    );
    assert_eq!(
        sample.warm(&["run", "--no-wait", "--", "echo", "ready"]),
        "ready\n"
    );
}

#[test]
fn a_detached_helper_can_keep_both_streams_open_after_the_command_exits() {
    let sample = Sample::new(&[]);
    let gate = tempfile::NamedTempFile::new_in(sample.root.path()).unwrap();
    let stdout = sample.root.path().join("stdout");
    let stderr = sample.root.path().join("stderr");
    let script = r#"
        pipe(my $ready, my $started) or die $!;
        my $child = fork() // die $!;
        if ($child == 0) {
            close $ready;
            POSIX::setsid() >= 0 or die $!;
            close $started;
            select undef, undef, undef, .02 while -e $ARGV[0];
            exit 0;
        }
        close $started;
        read($ready, my $byte, 1) == 0 or die $!;
        print STDOUT "output" x 20000;
        print STDERR "diagnostic" x 20000;
    "#;
    let mut child = sample
        .cmd()
        .args(["run", "--", "/usr/bin/perl", "-MPOSIX", "-e", script])
        .arg(gate.path())
        .stdout(fs::File::create(&stdout).unwrap())
        .stderr(fs::File::create(&stderr).unwrap())
        .spawn()
        .unwrap();

    crate::polling::wait_for(
        "Warm to finish while the helper is still running",
        std::time::Duration::from_secs(10),
        std::time::Duration::from_millis(10),
        || child.try_wait().unwrap().is_some(),
    );
    assert!(
        child.wait().unwrap().success(),
        "{}",
        fs::read_to_string(&stderr).unwrap()
    );
    assert_eq!(fs::read_to_string(stdout).unwrap(), "output".repeat(20000));
    assert_eq!(
        fs::read_to_string(stderr).unwrap(),
        "diagnostic".repeat(20000)
    );
}
