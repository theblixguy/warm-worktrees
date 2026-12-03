mod cache_snapshots;
mod preparation;
mod profiles;
mod typescript;

#[path = "../support/polling.rs"]
mod polling;

#[path = "../support/mod.rs"]
mod support;

use std::fs;
use support::Sample;

#[test]
fn duplicate_profile_options_identify_the_conflict() {
    let project = project(
        r#"{
            profiles: [
                {
                    executable: "pack",
                    caches: [
                        { directory: "a", addOption: "--dir" },
                        { directory: "b", addOption: "--dir" }
                    ]
                }
            ]
        }"#,
    );
    let output = project.cmd().args(["run", "--", "true"]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Each default option"));
}

#[test]
fn conditional_steps_reuse_previous_inputs_across_other_commands() {
    let project = project(
        r#"{
            poolSize: 1,
            prepare: [
                {
                    when: { executable: "cat", flags: ["-s"] },
                    run: [
                        "sh",
                        "-ec",
                        "mkdir -p out; cp input out/value; echo run >> out/runs"
                    ],
                    inputs: ["input"],
                    outputs: ["out"]
                }
            ]
        }"#,
    );

    assert_eq!(build(&project, &["sh", "-ec", "test ! -e out"]), "");
    assert_eq!(
        build(&project, &["cat", "-s", "out/value", "out/runs"]),
        "firstrun\n"
    );
    assert_eq!(
        build(&project, &["cat", "out/value", "out/runs"]),
        "firstrun\n"
    );
    assert_eq!(
        build(&project, &["cat", "-s", "out/value", "out/runs"]),
        "firstrun\n"
    );

    fs::write(project.repo.join("input"), "second").unwrap();
    assert_eq!(build(&project, &["cat", "out/value"]), "first");
    assert_eq!(
        build(&project, &["cat", "-s", "out/value", "out/runs"]),
        "secondrun\nrun\n"
    );
}

#[test]
fn consumer_between_two_writers_sees_intermediate_version() {
    let project = project(
        r#"{
            poolSize: 1,
            prepare: [
                {
                    run: ["cp", "input", "product"],
                    inputs: ["input"],
                    outputs: ["product"]
                },
                {
                    run: ["cp", "product", "copy"],
                    inputs: ["product"],
                    outputs: ["copy"]
                },
                {
                    when: { executable: "cat" },
                    inputs: ["input"],
                    run: ["sh", "-ec", "echo final > product"],
                    outputs: ["product"]
                }
            ]
        }"#,
    );

    assert_eq!(build(&project, &["cat", "copy", "product"]), "firstfinal\n");
    assert_eq!(build(&project, &["cat", "copy", "product"]), "firstfinal\n");
    assert_eq!(build(&project, &["head", "product"]), "first");
}

#[test]
fn preparation_reuses_linked_schema_until_its_contents_change() {
    let project = project(
        r#"{
            prepare: [
                {
                    inputs: ["schema"],
                    outputs: ["out"],
                    run: [
                        "sh",
                        "-ec",
                        "mkdir -p out; cat schema > out/value; echo run >> out/runs"
                    ]
                }
            ]
        }"#,
    );
    std::os::unix::fs::symlink("input", project.repo.join("schema")).unwrap();

    let args = ["cat", "out/value", "out/runs"];
    assert_eq!(build(&project, &args), "firstrun\n");
    assert_eq!(build(&project, &args), "firstrun\n");

    fs::write(project.repo.join("input"), "second").unwrap();
    assert_eq!(build(&project, &args), "secondrun\nrun\n");
}

#[test]
fn a_new_checkout_restores_saved_caches_after_the_original_is_removed() {
    let project = project(r#"{ copyToNewCheckouts: ["cache/", "cache"] }"#);
    let cache = project.repo.join("cache");
    fs::create_dir(&cache).unwrap();
    fs::write(cache.join("value"), "compiled").unwrap();

    for _ in 0..3 {
        project.warm(&["cache", "save"]);
    }

    fs::remove_dir_all(&cache).unwrap();
    assert!(
        !project
            .cmd()
            .args(["cache", "save"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(build(&project, &["cat", "cache/value"]), "compiled");
    assert!(!cache.exists());
}

#[test]
fn restoring_a_cache_skips_external_links() {
    let project = project(r#"{ copyToNewCheckouts: ["cache"] }"#);
    let outside = project.root.path().join("private");
    fs::write(&outside, "private").unwrap();
    fs::create_dir(project.repo.join("cache")).unwrap();
    std::os::unix::fs::symlink(&outside, project.repo.join("cache/link")).unwrap();

    assert_eq!(
        build(
            &project,
            &[
                "sh",
                "-ec",
                "test ! -e cache; mkdir cache; echo local > cache/link"
            ]
        ),
        ""
    );
    assert_eq!(fs::read_to_string(outside).unwrap(), "private");
}

#[test]
fn inferred_cache_paths_are_relative_to_the_manifest() {
    let project = project(
        r#"{
            profiles: [
                {
                    executable: "sh",
                    caches: [
                        {
                            directory: "cache",
                            manifest: { name: "Package.swift" }
                        }
                    ]
                }
            ]
        }"#,
    );
    fs::create_dir(project.repo.join("pkg")).unwrap();
    fs::write(project.repo.join("pkg/Package.swift"), "").unwrap();

    let from = project.repo.join("pkg");
    let args = [
        "run",
        "--from",
        from.to_str().unwrap(),
        "--",
        "sh",
        "-ec",
        "mkdir cache; echo ok > cache/product",
    ];
    assert!(project.cmd().args(args).output().unwrap().status.success());

    fs::write(project.repo.join("input"), "change").unwrap();
    let args = [
        "run",
        "--from",
        from.to_str().unwrap(),
        "--",
        "sh",
        "-ec",
        "cat cache/product",
    ];
    let output = project.cmd().args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"ok\n");
    assert!(!from.join("cache").exists());
}

fn project(config: impl std::fmt::Display) -> Sample {
    Sample::new(&[
        ("input", "first"),
        (".gitignore", "cache/\nout/\n"),
        ("warm.json5", &config.to_string()),
    ])
}

fn build(project: &Sample, args: &[&str]) -> String {
    let mut command = vec!["run", "--"];
    command.extend_from_slice(args);
    project.warm(&command)
}
