#[path = "cli/git.rs"]
mod git;
#[path = "cli/review.rs"]
mod review;
mod support;
#[path = "cli/worktree.rs"]
mod worktree;

use serde_json::Value;
use std::{fs, io::Write, process::Stdio};
use support::Sample;

#[test]
fn in_place_preserves_streams_arguments_and_exit_status() {
    let s = Sample::new(&[]);
    let mut p = s
        .cmd()
        .args([
            "run",
            "--in-place",
            "--",
            "sh",
            "-c",
            "cat; printf %s \"$1\" >&2; exit 19",
            "_",
            "a * --output",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    p.stdin.take().unwrap().write_all(&[0, 255, 10]).unwrap();

    let out = p.wait_with_output().unwrap();
    assert_eq!(out.stdout, [0, 255, 10]);
    assert_eq!(out.stderr, b"a * --output");
    assert_eq!(out.status.code(), Some(19));
}

#[test]
fn in_place_rejects_checkout_options_before_running_the_command() {
    let s = Sample::new(&[]);
    for flags in [
        vec!["--pool-size", "1"],
        vec!["--wait", "1"],
        vec!["--no-wait"],
        vec!["--output", "out"],
        vec!["--symbols", "bin"],
        vec!["--write-back"],
    ] {
        assert!(
            !s.cmd()
                .args(["run", "--in-place"])
                .args(flags)
                .args(["--", "touch", "ran"])
                .output()
                .unwrap()
                .status
                .success()
        );
    }

    assert!(!s.repo.join("ran").exists());
}

#[test]
fn history_and_explain_validate_the_completed_command() {
    let s = Sample::new(&[]);
    s.warm(&["run", "--", "true"]);

    let mut row: Value = serde_json::from_str(&s.warm(&["explain", "--json"])).unwrap();
    assert_eq!(row["command"], serde_json::json!(["true"]));

    let history: Vec<Value> = serde_json::from_str(&s.warm(&["history", "--json"])).unwrap();
    assert_eq!(row, history[0]);

    let path = std::path::PathBuf::from(row["log"].as_str().unwrap()).with_file_name("report.json");
    for phase in ["syncMs", "buildMs", "deliveryMs"] {
        assert!(row[phase].as_f64().unwrap() > 0.0, "missing {phase}");
    }

    for command in [
        serde_json::json!([]),
        serde_json::json!([""]),
        serde_json::json!(["", "argument"]),
    ] {
        row["command"] = command;
        fs::write(&path, row.to_string()).unwrap();

        let result = s.cmd().arg("history").output().unwrap();
        assert!(!result.status.success());

        let message = String::from_utf8_lossy(&result.stderr);
        assert!(
            message.contains("command") && message.contains(path.to_str().unwrap()),
            "{message}"
        );
    }
}

#[test]
fn commands_and_subcommand_help_work_outside_a_repository() {
    let s = Sample::new(&[]);
    let dir = s.root.path();
    for flag in ["-V", "--version"] {
        let output = s.cmd().current_dir(dir).arg(flag).output().unwrap();
        assert!(output.status.success(), "{flag}");
        assert_eq!(
            output.stdout,
            concat!(env!("CARGO_PKG_VERSION"), "\n").as_bytes(),
            "{flag}"
        );
    }

    let prune = s
        .cmd()
        .current_dir(dir)
        .args(["pool", "prune"])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&prune.stderr);
    assert!(
        !prune.status.success() && error.contains("--keep"),
        "{error}"
    );

    let out = s
        .cmd()
        .current_dir(dir)
        .args(["pool", "remove", "--help"])
        .output()
        .unwrap();
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && help.contains("--all") && help.contains("--dry-run"));

    for flags in [vec![], vec!["1", "--all", "--yes"], vec!["--all"]] {
        let out = s
            .cmd()
            .current_dir(dir)
            .args(["pool", "remove"])
            .args(&flags)
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && error.contains("warm pool remove"),
            "{flags:?}: {error}"
        );
    }

    let commands: Vec<Value> = serde_json::from_slice(
        &s.cmd()
            .current_dir(dir)
            .args(["commands", "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let usages: Vec<_> = commands
        .iter()
        .map(|entry| entry["usage"].as_str().unwrap())
        .collect();

    assert!(usages.contains(&"pool <command>"));
    assert!(usages.contains(&"cache <command>"));
    assert!(usages.iter().any(|line| line.starts_with("pool remove ")
        && line.contains("<n>")
        && line.contains("--all")
        && line.contains("--yes")
        && line.contains("--dry-run")));
    assert!(usages.iter().any(|line| line.starts_with("run ")
        && line.contains("--write-back")
        && line.contains("-- <command>")));
}

#[test]
fn repeatable_outputs_and_child_arguments_reach_their_destinations() {
    let sample = Sample::new(&[]);
    let literal = [
        "--help",
        "--output",
        "one two",
        "",
        "--",
        "--no-wait",
        "--version",
    ];

    let out = sample
        .cmd()
        .args([
            "run",
            "--output",
            "out/a",
            "--output",
            "out/b",
            "--raw",
            "--",
            "sh",
            "-ec",
            r#"mkdir out; printf alpha >out/a; printf bravo >out/b; printf '%s\0' "$@""#,
            "child",
        ])
        .args(literal)
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, format!("{}\0", literal.join("\0")).as_bytes());
    assert_eq!(fs::read(sample.repo.join("out/a")).unwrap(), b"alpha");
    assert_eq!(fs::read(sample.repo.join("out/b")).unwrap(), b"bravo");
}

#[test]
fn run_refuses_misplaced_commands_and_conflicting_wait_options() {
    let sample = Sample::new(&[]);
    let error = |flags: &[&str]| {
        let out = sample.cmd().args(flags).output().unwrap();
        assert!(!out.status.success(), "{flags:?}");
        String::from_utf8(out.stderr).unwrap()
    };

    let hint = "before the build command";
    for flags in [&["run", "echo", "--", "unexpected"][..], &["run", "echo"]] {
        let message = error(flags);
        assert!(message.contains(hint), "{flags:?}: {message}");
    }

    for (flags, expected) in [
        (&["run", "--output", "--", "true"][..], "argument missing"),
        (
            &["run", "--wait", "5", "--no-wait", "--", "true"],
            "cannot be used",
        ),
        (
            &["run", "--no-wait", "--wait", "5", "--", "true"],
            "cannot be used",
        ),
    ] {
        let message = error(flags);
        assert!(message.contains(expected), "{flags:?}: {message}");
        assert!(!message.contains(hint), "{flags:?}: {message}");
    }
}

#[test]
fn command_discovery_needs_no_git_executable() {
    let s = Sample::new(&[]);
    let out = s
        .cmd()
        .env("PATH", "")
        .env("GIT_INDEX_FILE", "another-index")
        .args(["commands", "--json"])
        .output()
        .unwrap();

    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("acquire"));
}

#[test]
fn builds_inherit_current_values_and_clear_repository_local_git_overrides() {
    let sample = Sample::new(&[("input", "tracked")]);
    for expected in ["first", "second"] {
        let out = sample
            .cmd()
            .env("GIT_INDEX_FILE", sample.root.path().join("other-index"))
            .env("TEST_SETTING", expected)
            .args([
                "run",
                "--",
                "sh",
                "-ec",
                r#"test -z "${GIT_INDEX_FILE+x}"; printf %s "$TEST_SETTING"; git show :input"#,
            ])
            .output()
            .unwrap();

        assert_eq!(support::success(out), format!("{expected}tracked"));
    }
}

#[test]
fn pool_size_limits_apply_to_the_cli_configuration_and_core() {
    use warm_core::{PoolSize, config::Profiles, repo::Repo};
    static EMPTY: Profiles = Profiles::new("[]", &[]);
    let sample = Sample::new(&[]);
    let repo = Repo::open(&EMPTY, &sample.repo).unwrap();
    for size in [0, 1, 128, 129] {
        let valid = matches!(size, 1 | 128);
        let argument = size.to_string();
        assert_eq!(PoolSize::try_from(size).is_ok(), valid);
        let result = sample
            .cmd()
            .args(["run", "--pool-size", &argument, "--", "true"])
            .output()
            .unwrap();
        assert_eq!(result.status.success(), valid, "{result:?}");
        let config = sample.repo.join("warm.json5");
        fs::write(&config, format!("{{poolSize: {size}}}")).unwrap();
        assert_eq!(warm_core::config::Config::load(&repo).is_ok(), valid);
        fs::remove_file(config).unwrap();
    }
}

#[test]
fn core_rejects_empty_commands_before_creating_a_checkout() {
    use warm_core::{Logging, Options, build, config::Profiles, process, repo::Repo};
    static EMPTY: Profiles = Profiles::new("[]", &[]);
    let sample = Sample::new(&[]);
    let mut repo = Repo::open(&EMPTY, &sample.repo).unwrap();
    let options = Options {
        logging: Logging::Raw,
        pool_size: None,
        wait: std::time::Duration::ZERO,
        outputs: vec![],
        symbols: vec![],
        write_back: false,
    };
    for cmd in [vec![], vec![String::new()]] {
        for result in [
            build::run(&mut repo, &cmd, &options),
            process::in_place(&repo, &cmd, &std::collections::BTreeMap::new()),
        ] {
            assert!(result.unwrap_err().to_string().contains("build command"));
        }
    }
    assert!(!sample.repo.join(".git/warm/pool.lock").exists());
}

#[test]
fn duplicate_compiler_names_are_rejected_before_a_build() {
    use warm_core::{config::Profiles, repo::Repo};
    static DUPLICATE: Profiles = Profiles::new(
        "[]",
        &[warm_typescript::COMPILER, warm_typescript::COMPILER],
    );
    let sample = Sample::new(&[]);
    let error = Repo::open(&DUPLICATE, &sample.repo).unwrap_err();
    assert!(
        error.to_string().contains("Duplicate compiler typescript"),
        "{error}"
    );
}
