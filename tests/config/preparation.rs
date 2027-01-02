use super::{build, project};
use serde_json::json;
use std::{
    fs::{self, FileTimes},
    time::{Duration, SystemTime},
};

#[test]
fn preparation_depends_on_its_settings_and_inputs() {
    let mut config = json!({
        "poolSize": 1,
        "prepare": [{
            "inputs": ["input"],
            "outputs": ["out"],
            "run": ["sh", "-ec", r#"mkdir -p out; printf . >> "$WARM_CACHE_DIR/runs"; cp "$WARM_CACHE_DIR/runs" out/runs"#]
        }]
    });
    let sample = project(&config);
    let run = |settings: &serde_json::Value| {
        fs::write(sample.repo.join("warm.json5"), settings.to_string()).unwrap();
        build(&sample, &["cat", "out/runs"])
    };
    assert_eq!(run(&config), ".");
    config["poolSize"] = json!(2);
    assert_eq!(run(&config), ".");
    config["profiles"] = json!([{"executable": "cat", "caches": [{"directory": "objects"}]}]);
    assert_eq!(run(&config), ".");

    fs::write(sample.repo.join("input"), "changed").unwrap();
    assert_eq!(run(&config), "..");
    config["env"] = json!({"VARIANT":"release"});
    assert_eq!(run(&config), "...");

    config["prepare"][0]["inputs"] = json!(["warm.json5"]);
    assert_eq!(run(&config), "....");
    config["profiles"][0]["caches"][0]["directory"] = json!("other");
    assert_eq!(run(&config), ".....");
}

#[test]
fn unchanged_generated_files_keep_their_modification_times() {
    let repo = project(json!({
        "prepare": [
            {
                "inputs": ["specs/*.txt"],
                "outputs": ["out"],
                "run": [
                    "sh",
                    "-ec",
                    "mkdir -p out; cat specs/*.txt > out/value; echo fixed > out/fixed; echo run >> out/runs"
                ]
            }
        ]
    }));
    fs::create_dir(repo.repo.join("specs")).unwrap();
    let input = repo.repo.join("specs/name.txt");
    fs::write(&input, "first").unwrap();
    let worktree = repo.warm(&["run", "--raw", "--", "pwd"]);
    let fixed = std::path::Path::new(worktree.trim()).join("out/fixed");
    let timestamp = SystemTime::UNIX_EPOCH + Duration::from_millis(946_684_800_125);
    fs::set_times(&fixed, FileTimes::new().set_modified(timestamp)).unwrap();
    fs::write(repo.repo.join("input"), "irrelevant").unwrap();
    assert_eq!(build(&repo, &["cat", "out/runs"]), "run\n");

    fs::write(input, "second").unwrap();
    assert_eq!(
        build(&repo, &["cat", "out/value", "out/runs"]),
        "secondrun\nrun\n"
    );
    assert_eq!(fs::metadata(fixed).unwrap().modified().unwrap(), timestamp);
    assert!(
        repo.warm(&["explain"])
            .contains("Input changed: specs/name.txt")
    );
}

#[test]
fn consumers_of_globs_watch_matching_generated_files() {
    let repo = project(json!({
        "prepare": [
            {
                "inputs": ["spec"],
                "outputs": ["out/gen"],
                "run": [
                    "sh",
                    "-ec",
                    r#"mkdir -p out/gen
rm -f out/gen/*
while read -r name value; do
    echo "$value" > "out/gen/$name"
done < spec"#
                ]
            },
            {
                "inputs": ["out/gen/*.txt", "out/gen/*.cfg"],
                "outputs": ["out/report"],
                "run": [
                    "sh",
                    "-ec",
                    "cat out/gen/*.txt out/gen/*.cfg > out/report; echo run >> \"$WARM_CACHE_DIR/count\""
                ]
            }
        ]
    }));
    let spec = repo.repo.join("spec");
    let args = ["sh", "-ec", "cat out/report \"$WARM_CACHE_DIR/count\""];

    fs::write(&spec, "a.txt one\nb.cfg two\n").unwrap();
    assert_eq!(build(&repo, &args), "one\ntwo\nrun\n");

    fs::write(&spec, "a.txt one\nb.cfg two\nc.bin ignored\n").unwrap();
    assert_eq!(build(&repo, &args), "one\ntwo\nrun\n");

    fs::write(spec, "a.txt three\nb.cfg two\n").unwrap();
    assert_eq!(build(&repo, &args), "three\ntwo\nrun\nrun\n");
}

#[test]
fn directory_input_notices_empty_directories_beside_mirrored_files() {
    let repo = project(json!({
        "includeIgnored": ["out/data"],
        "prepare": [
            {
                "inputs": ["out/data"],
                "outputs": ["listing"],
                "run": ["sh", "-ec", "ls out/data > listing"]
            }
        ]
    }));
    let data = repo.repo.join("out/data");
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join("schema"), "schema").unwrap();
    assert_eq!(build(&repo, &["cat", "listing"]), "schema\n");

    fs::create_dir(data.join("empty")).unwrap();
    assert_eq!(build(&repo, &["cat", "listing"]), "empty\nschema\n");
}

#[test]
fn generated_directory_input_includes_empty_subdirectories() {
    let repo = project(json!({
        "prepare": [
            {
                "inputs": ["input"],
                "outputs": ["out/gen"],
                "run": [
                    "sh",
                    "-ec",
                    "mkdir -p out/gen/$(cat input); touch out/gen/fixed"
                ]
            },
            {
                "inputs": ["out/gen"],
                "outputs": ["listing"],
                "run": ["sh", "-ec", "ls out/gen > listing"]
            }
        ]
    }));
    assert_eq!(build(&repo, &["cat", "listing"]), "first\nfixed\n");

    fs::write(repo.repo.join("input"), "second").unwrap();
    assert_eq!(build(&repo, &["cat", "listing"]), "first\nfixed\nsecond\n");
}

#[test]
fn named_environment_inputs_distinguish_empty_from_unset() {
    let repo = project(json!({
        "prepare": [
            {
                "envInputs": ["BUILD_VARIANT"],
                "outputs": ["out/report"],
                "run": [
                    "sh",
                    "-ec",
                    "mkdir -p out; echo \"${BUILD_VARIANT-unset}\" > out/report; echo run >> \"$WARM_CACHE_DIR/count\""
                ]
            }
        ]
    }));
    let call = |variant: Option<&str>| {
        let mut cmd = repo.cmd();
        if let Some(value) = variant {
            cmd.env("BUILD_VARIANT", value);
        } else {
            cmd.env_remove("BUILD_VARIANT");
        }

        super::support::success(
            cmd.args([
                "run",
                "--",
                "sh",
                "-ec",
                "cat out/report; wc -l < \"$WARM_CACHE_DIR/count\" | tr -d ' '",
            ])
            .output()
            .unwrap(),
        )
    };

    assert_eq!(call(Some("debug")), "debug\n1\n");
    assert_eq!(call(Some("debug")), "debug\n1\n");
    assert_eq!(call(Some("")), "\n2\n");
    assert_eq!(call(None), "unset\n3\n");
}

#[test]
fn switching_commands_rebuilds_shared_output() {
    let steps: Vec<_> = ["cat", "head"]
        .iter()
        .map(|name| {
            json!({
                "when": { "executable": name },
                "inputs": ["input"],
                "outputs": ["product"],
                "run": ["sh", "-ec", format!("echo {name} > product")]
            })
        })
        .collect();
    let repo = project(json!({ "prepare": steps }));
    for name in ["cat", "head", "cat"] {
        assert_eq!(build(&repo, &[name, "product"]), format!("{name}\n"));
    }
}

#[test]
fn repeated_builds_reuse_two_steps_that_populate_one_directory() {
    let repo = project(json!({
        "prepare": [
            {
                "inputs": ["input"],
                "outputs": ["out"],
                "run": [
                    "sh",
                    "-ec",
                    "mkdir -p out; cp input out/base; echo base >> out/runs"
                ]
            },
            {
                "when": { "executable": "cat" },
                "inputs": ["input"],
                "outputs": ["out"],
                "run": ["sh", "-ec", "cp input out/extra; echo extra >> out/runs"]
            }
        ]
    }));
    assert_eq!(build(&repo, &["head", "out/base"]), "first");

    let args = ["cat", "out/base", "out/extra", "out/runs"];
    assert_eq!(build(&repo, &args), "firstfirstbase\nextra\n");
    assert_eq!(build(&repo, &args), "firstfirstbase\nextra\n");

    fs::write(repo.repo.join("input"), "second").unwrap();
    assert_eq!(
        build(&repo, &args),
        "secondsecondbase\nextra\nbase\nextra\n"
    );
    assert_eq!(
        build(
            &repo,
            &["sh", "-ec", "test ! -e out/extra; cat out/base out/runs"]
        ),
        "secondbase\n"
    );
}

#[test]
fn one_off_export_keeps_unrelated_preparation_and_clears_product() {
    let repo = project(json!({
        "prepare": [
            {
                "when": { "executable": "cat" },
                "inputs": ["input"],
                "outputs": ["prepared"],
                "run": [
                    "sh",
                    "-ec",
                    "cp input prepared; echo run >> \"$WARM_CACHE_DIR/count\""
                ]
            }
        ]
    }));
    assert_eq!(build(&repo, &["cat", "prepared"]), "first");

    build(
        &repo,
        &["sh", "-ec", "mkdir -p out; echo stale > out/product"],
    );
    repo.warm(&[
        "run",
        "--output",
        "out/product",
        "--",
        "sh",
        "-ec",
        "test ! -e out/product; mkdir -p out; cp input out/product",
    ]);

    assert_eq!(build(&repo, &["cat", "prepared"]), "first");
    assert_eq!(
        build(&repo, &["sh", "-ec", "cat \"$WARM_CACHE_DIR/count\""]),
        "run\n"
    );
}

#[test]
fn consumers_check_skipped_generators_before_reusing_their_outputs() {
    let repo = project(json!({
        "prepare": [
            {
                "when": { "executable": "cat" },
                "inputs": ["input"],
                "outputs": ["out/gen"],
                "run": [
                    "sh",
                    "-ec",
                    "mkdir -p out/gen; cp input out/gen/value.txt"
                ]
            },
            {
                "when": { "executable": "cat" },
                "inputs": ["out/gen/*.txt"],
                "outputs": ["intermediate"],
                "run": ["cp", "out/gen/value.txt", "intermediate"]
            },
            {
                "inputs": ["intermediate"],
                "outputs": ["bundle"],
                "run": ["cp", "intermediate", "bundle"]
            }
        ]
    }));
    let failure = || {
        let res = repo
            .cmd()
            .args(["run", "--", "head", "bundle"])
            .output()
            .unwrap();
        assert!(!res.status.success());

        String::from_utf8(res.stderr).unwrap()
    };

    assert!(failure().contains("needs out/gen"));
    assert_eq!(build(&repo, &["cat", "bundle"]), "first");
    assert_eq!(build(&repo, &["head", "bundle"]), "first");

    fs::write(repo.repo.join("input"), "second").unwrap();
    assert!(failure().contains("Input changed: input"));
    assert_eq!(build(&repo, &["cat", "bundle"]), "second");
}

#[test]
fn successful_command_edits_persist_but_failed_build_discards_prepared_files() {
    let repo = project(json!({
        "prepare": [
            {
                "when": { "executable": "cat" },
                "inputs": ["input"],
                "outputs": ["prepared"],
                "run": ["cp", "input", "prepared"]
            }
        ]
    }));
    assert_eq!(build(&repo, &["cat", "prepared"]), "first");

    build(&repo, &["sh", "-ec", "echo replacement > prepared"]);
    assert_eq!(build(&repo, &["cat", "prepared"]), "replacement\n");
    assert!(
        !repo
            .cmd()
            .args(["run", "--", "sh", "-ec", "echo partial > prepared; exit 1"])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(build(&repo, &["cat", "prepared"]), "first");
}

#[test]
fn shell_patterns_watch_matching_visible_files_and_explicit_dotfiles() {
    let repo = project(json!({
        "prepare": [{
            "inputs": ["specs/**/@(one|two){1..2}.txt", "specs/.watched"],
            "outputs": ["out"],
            "run": ["sh", "-ec", "mkdir -p out; echo run >> out/runs"]
        }]
    }));
    let specs = repo.repo.join("specs");
    fs::create_dir_all(specs.join(".hidden")).unwrap();
    for name in ["one1.txt", ".watched", ".hidden/one1.txt", "other.txt"] {
        fs::write(specs.join(name), "one").unwrap();
    }

    let runs = ["cat", "out/runs"];
    assert_eq!(build(&repo, &runs), "run\n");

    fs::write(specs.join(".hidden/one1.txt"), "two").unwrap();
    fs::write(specs.join("other.txt"), "two").unwrap();
    assert_eq!(build(&repo, &runs), "run\n");

    fs::write(specs.join("one1.txt"), "two").unwrap();
    assert_eq!(build(&repo, &runs), "run\nrun\n");

    fs::write(specs.join(".watched"), "two").unwrap();
    assert_eq!(build(&repo, &runs), "run\nrun\nrun\n");
}
