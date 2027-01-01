use crate::{cli, execute};
use clap::FromArgMatches;
use std::{cell::Cell, env, fs, process::Command};

thread_local! {
    pub(super) static CONFIG_READS: Cell<u32> = const { Cell::new(0) };
    pub(super) static INSPECTIONS: Cell<u32> = const { Cell::new(0) };
    pub(super) static NATIVE_CHECKSUMS: Cell<u32> = const { Cell::new(0) };
}

#[test]
fn inspection_and_checksum_counts_follow_project_changes() {
    // The build installs process-wide signal handlers and takes a machine permit.
    if env::var_os("WARM_TEST_INSPECTION_COUNTS").is_none() {
        let root = tempfile::tempdir().unwrap();
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env("WARM_TEST_INSPECTION_COUNTS", "1")
            .env("WARM_HOME", root.path().join("machine"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("NODE_OPTIONS")
            .env_remove("NODE_PATH")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}"
        );
        return;
    }

    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("source");
    fs::create_dir(&repo).unwrap();
    for args in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.name=Warm",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--no-gpg-sign",
            "--allow-empty",
            "-qm",
            "initial",
        ],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
    }
    fs::write(repo.join("main.ts"), "export const x = 1;").unwrap();
    let config = repo.join("tsconfig.json");
    let tsc = env::var("WARM_TEST_TSC").unwrap_or_else(|_| "tsc".into());
    let run = || {
        let mut args = cli::program()
            .try_get_matches_from(["warm", "run", "--from", repo.to_str().unwrap(), "--", &tsc])
            .unwrap();
        assert_eq!(
            execute(cli::Action::from_arg_matches_mut(&mut args).unwrap()).unwrap(),
            0
        );
        (
            INSPECTIONS.replace(0),
            CONFIG_READS.replace(0),
            NATIVE_CHECKSUMS.replace(0),
        )
    };

    let configure = |incremental: bool| {
        let project = serde_json::json!({
            "compilerOptions": {"outDir": "dist", "types": [], "incremental": incremental},
            "files": ["main.ts"]
        });
        fs::write(&config, project.to_string()).unwrap();
    };
    configure(false);
    assert_eq!(run(), (1, 0, 0), "non-incremental build");
    configure(true);
    assert_eq!(run(), (1, 1, 1), "first incremental build");
    assert_eq!(run(), (0, 0, 0), "unchanged build");
}
