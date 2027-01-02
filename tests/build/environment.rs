use crate::support::{self, Sample, git, success};
use std::{
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::Command,
};

#[test]
fn invalid_environment_settings_fail_before_the_command_runs() {
    let project = Sample::new(&[]);
    for (key, value) in [
        ("", "value"),
        ("BAD=KEY", "value"),
        ("BAD\0KEY", "value"),
        ("KEY", "bad\0value"),
        ("PWD", "elsewhere"),
        ("WARM_CACHE_DIR", "elsewhere"),
    ] {
        let config = serde_json::json!({"env": {(key): value}});
        fs::write(project.repo.join("warm.json5"), config.to_string()).unwrap();
        for args in [
            &["doctor"][..],
            &["run", "--", "true"],
            &["run", "--in-place", "--", "true"],
        ] {
            let result = project.cmd().args(args).output().unwrap();
            assert!(!result.status.success(), "{args:?} accepted {config}");
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(
                error.contains("warm.json5") && error.contains("env"),
                "{error}"
            );
        }
    }
}

#[test]
fn commands_receive_environment_names_and_values_verbatim() {
    let project = Sample::new(&[("warm.json5", r#"{env: {"build.mode": "a=b"}}"#)]);
    for args in [
        &["run", "--", "printenv", "build.mode"][..],
        &["run", "--in-place", "--", "printenv", "build.mode"],
    ] {
        let output = project.cmd().args(args).output().unwrap();
        assert_eq!(success(output), "a=b\n");
    }
}

#[test]
fn an_npm_script_uses_the_dependency_installed_in_its_build_checkout() {
    let project = Sample::new(&[
        (".gitignore", "node_modules/\n"),
        (
            "package.json",
            r#"{"name":"sample","private":true,"dependencies":{"project-tool":"file:old"}}"#,
        ),
        (
            "packages/app/package.json",
            r#"{"name":"app","scripts":{"build":"\"$WARM_TEST_CLI\" run -- project-tool"}}"#,
        ),
        (
            "old/package.json",
            r#"{"name":"project-tool","version":"1.0.0","bin":{"project-tool":"cli.sh"}}"#,
        ),
        (
            "new/package.json",
            r#"{"name":"project-tool","version":"2.0.0","bin":{"project-tool":"cli.sh"}}"#,
        ),
        ("old/cli.sh", "#!/bin/sh\necho old\n"),
        ("new/cli.sh", "#!/bin/sh\necho new\n"),
        (
            "warm.json5",
            r"{prepare:[{run:['npm','ci'],inputs:['package-lock.json'],outputs:['node_modules']}]}",
        ),
    ]);
    for dir in ["old", "new"] {
        fs::set_permissions(
            project.repo.join(dir).join("cli.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }

    let npm = |args: &[&str]| {
        success(
            support::git_environment::command("npm")
                .args(args)
                .current_dir(&project.repo)
                .env("WARM_TEST_CLI", env!("CARGO_BIN_EXE_warm"))
                .env("WARM_HOME", project.root.path().join("machine"))
                .env("npm_config_cache", project.root.path().join("npm-cache"))
                .env("npm_config_offline", "true")
                .env("npm_config_audit", "false")
                .env("npm_config_fund", "false")
                .output()
                .unwrap(),
        )
    };
    npm(&["install"]);
    fs::write(
        project.repo.join("package.json"),
        r#"{"name":"sample","private":true,"dependencies":{"project-tool":"file:new"}}"#,
    )
    .unwrap();
    fs::remove_file(project.repo.join("package-lock.json")).unwrap();
    let modules = project.repo.join("node_modules");
    let old_install = project.root.path().join("old-install");
    fs::rename(&modules, &old_install).unwrap();
    npm(&["install", "--package-lock-only"]);
    fs::rename(old_install, modules).unwrap();

    assert_eq!(
        success(
            Command::new(project.repo.join("node_modules/.bin/project-tool"))
                .output()
                .unwrap()
        ),
        "old\n"
    );

    for _ in 0..2 {
        assert_eq!(
            npm(&["--prefix", "packages/app", "run", "--silent", "build"]),
            "new\n"
        );

        if project.repo.join("node_modules").exists() {
            fs::remove_dir_all(project.repo.join("node_modules")).unwrap();
        }
    }
}

#[test]
fn path_preserves_search_order_and_resolves_source_worktree_aliases() {
    let sample = Sample::new(&[
        ("tool.sh", "#!/bin/sh\nprintf checkout"),
        ("packages/app/input", ""),
        (".gitignore", "bin/\n"),
        (
            "warm.json5",
            r"{
                prepare: [{
                    run: ['sh', '-ec', 'mkdir -p packages/app/bin; install -m 755 tool.sh packages/app/bin/identify'],
                    inputs: ['tool.sh'],
                    outputs: ['packages/app/bin'],
                }],
            }",
        ),
    ]);
    let alias = sample.root.path().join("linked");
    symlink(&sample.repo, &alias).unwrap();

    let app = alias.join("packages/app");
    let bin = app.join("bin");
    let external = sample.root.path().join("external");
    fs::create_dir(&external).unwrap();
    fs::write(external.join("identify"), "#!/bin/sh\nprintf external").unwrap();
    fs::set_permissions(external.join("identify"), fs::Permissions::from_mode(0o755)).unwrap();

    let identify = |dirs: &[&Path], from: Option<&Path>| {
        let mut paths: Vec<_> = dirs.iter().map(|p| p.to_path_buf()).collect();
        paths.extend(env::split_paths(&env::var_os("PATH").unwrap()));

        let mut cmd = sample.cmd();
        cmd.env("PATH", env::join_paths(paths).unwrap())
            .current_dir(&app)
            .arg("run");
        if let Some(path) = from {
            cmd.arg("--from").arg(path);
        }

        success(cmd.args(["--", "identify"]).output().unwrap())
    };

    assert_eq!(identify(&[&bin, &external], None), "checkout");
    assert_eq!(identify(&[&external, &bin], None), "external");

    let alias_pkg = sample.root.path().join("alias-pkg");
    symlink(&app, &alias_pkg).unwrap();

    assert_eq!(
        identify(&[&alias_pkg.join("bin"), &external], None),
        "checkout"
    );
    assert_eq!(identify(&[Path::new("./bin"), &external], None), "checkout");

    let sibling = sample.root.path().join("feature");
    git(
        &sample.repo,
        &[
            "worktree",
            "add",
            "-qb",
            "feature",
            sibling.to_str().unwrap(),
        ],
    );
    fs::write(sibling.join("tool.sh"), "#!/bin/sh\nprintf feature").unwrap();

    assert_eq!(
        identify(&[&bin, &external], Some(&sibling.join("packages/app"))),
        "feature"
    );
}

#[test]
fn preparation_keeps_raw_binary_stdout_on_cold_and_repeated_runs() {
    check_preparation_streams(&["--raw"], r"printf '\000\375\012'", &[0, 253, 10]);
}

#[test]
fn preparation_keeps_captured_stdout_on_cold_and_repeated_runs() {
    check_preparation_streams(&[], r#"echo '{"ok":true}'"#, b"{\"ok\":true}\n");
}

fn check_preparation_streams(args: &[&str], script: &str, expected: &[u8]) {
    let sample = Sample::new(&[
        ("input", "first"),
        (
            "warm.json5",
            r"{
                prepare: [{
                    run: ['sh', '-ec', 'echo installing; echo progress >&2; mkdir -p out; touch out/ready'],
                    inputs: ['input'],
                    outputs: ['out/ready'],
                }],
            }",
        ),
    ]);
    let run = || {
        sample
            .cmd()
            .arg("run")
            .args(args)
            .args(["--", "sh", "-c", script])
            .output()
            .unwrap()
    };
    let first = run();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(first.stdout, expected);
    assert!(String::from_utf8_lossy(&first.stderr).contains("installing"));
    assert!(String::from_utf8_lossy(&first.stderr).contains("progress"));

    let repeat = run();
    assert!(repeat.status.success());
    assert_eq!(repeat.stdout, expected);
    assert_eq!(repeat.stderr, b"");

    let report: serde_json::Value =
        serde_json::from_str(&sample.warm(&["explain", "--json"])).unwrap();
    assert!(report["reuse"]["preparation"][0]["reason"].is_null());
}
