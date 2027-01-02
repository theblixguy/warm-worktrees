mod support;

use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use serde_json::Value;
use support::{Sample, success};

#[test]
fn cargo_reuses_workspace_dependencies_when_a_nested_executable_changes() {
    let sample = Sample::new(&[
        (
            "rust/Cargo.toml",
            "[workspace]\nmembers=['app','lib']\nresolver='2'",
        ),
        (
            "rust/lib/Cargo.toml",
            "[package]\nname='shared_probe'\nversion='0.1.0'\nedition='2021'",
        ),
        ("rust/lib/src/lib.rs", "pub fn value()->u32 {19}"),
        (
            "rust/app/Cargo.toml",
            "[package]\nname='client'\nversion='0.1.0'\nedition='2021'\n[dependencies]\nshared_probe={path='../lib'}",
        ),
        ("rust/app/src/main.rs", "fn main() {}"),
    ]);
    let dir = sample.repo.join("rust/app/src");
    for target in [None, Some("custom-target")] {
        let build = |factor: i32| {
            fs::write(
                dir.join("main.rs"),
                format!("fn main() {{ println!(\"{{}}\", {factor} * shared_probe::value()); }}"),
            )
            .unwrap();

            let mut cmd = sample.cmd();
            cmd.current_dir(&dir).env_remove("CARGO_TARGET_DIR");
            if let Some(name) = target {
                cmd.env("CARGO_TARGET_DIR", name);
            }

            let output = success(
                cmd.args([
                    "run",
                    "--raw",
                    "--",
                    "cargo",
                    "run",
                    "--offline",
                    "--message-format=json",
                ])
                .output()
                .unwrap(),
            );
            let (messages, answer) = output.trim_end().rsplit_once('\n').unwrap();
            assert_eq!(answer, (factor * 19).to_string());

            messages
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .find(|msg| {
                    msg["reason"] == "compiler-artifact" && msg["target"]["name"] == "shared_probe"
                })
                .expect("Cargo reports the shared library it used")
        };

        let library = build(1);
        let first_checkout = checkout(&sample);
        let target_dir = first_checkout.join(target.map_or_else(
            || PathBuf::from("rust/target"),
            |name| Path::new("rust/app/src").join(name),
        ));
        assert!(
            library["filenames"]
                .as_array()
                .unwrap()
                .iter()
                .any(|file| { Path::new(file.as_str().unwrap()).starts_with(&target_dir) })
        );
        assert_eq!(
            build(2)["fresh"],
            true,
            "Cargo rebuilt the unchanged library"
        );
        assert_eq!(
            checkout(&sample),
            first_checkout,
            "both builds must use the same checkout"
        );
    }
}

#[test]
fn cargo_can_read_an_untracked_input_in_the_target_directory() {
    let sample = Sample::new(&[
        (
            "Cargo.toml",
            "[package]\nname='sample'\nversion='0.1.0'\nedition='2024'",
        ),
        (
            "src/main.rs",
            r#"fn main() { print!("{}", include_str!("../target/input.txt")); }"#,
        ),
    ]);
    fs::create_dir(sample.repo.join("target")).unwrap();
    for value in ["first", "edited"] {
        fs::write(sample.repo.join("target/input.txt"), value).unwrap();
        let result = sample.warm(&[
            "run",
            "--",
            "cargo",
            "run",
            "--offline",
            "--quiet",
            "--target-dir",
            "target",
        ]);
        assert_eq!(result, value);
    }
}

#[test]
fn swiftpm_tests_see_edited_sources_and_reuse_an_unchanged_dependency() {
    let sample = Sample::new(&[
        (
            "pkg/Package.swift",
            r#"// swift-tools-version: 6.0
import PackageDescription
let package = Package(name:"Sample", platforms:[.macOS(.v13)], targets:[
    .target(name:"Stable"), .target(name:"Answer", dependencies:["Stable"]),
    .testTarget(name:"AnswerTests", dependencies:["Answer"])
])
"#,
        ),
        (
            "pkg/Sources/Stable/Stable.swift",
            "public func baseValue() -> Int {19}",
        ),
        (
            "pkg/Sources/Answer/Answer.swift",
            "import Stable\npublic func answer() -> Int {baseValue()}",
        ),
        (
            "pkg/Tests/AnswerTests/AnswerTests.swift",
            r#"import Answer
import Foundation
import Testing
@Test func computesAnswer() throws {
    let expected = try #require(ProcessInfo.processInfo.environment["EXPECTED_ANSWER"].flatMap(Int.init))
    #expect(answer() == expected)
}
"#,
        ),
    ]);
    let dir = sample.repo.join("pkg/Sources/Answer");
    for scratch in [None, Some("../../scratch")] {
        let build = |factor: i32| {
            fs::write(
                dir.join("Answer.swift"),
                format!("import Stable\npublic func answer() -> Int {{baseValue() * {factor}}}"),
            )
            .unwrap();

            let mut cmd = sample.cmd();
            cmd.current_dir(&dir)
                .args(["run", "--raw", "--", "swift", "test", "--disable-xctest"]);
            for (flag, name) in [
                ("--cache-path", "cache"),
                ("--config-path", "config"),
                ("--security-path", "security"),
            ] {
                cmd.arg(flag).arg(sample.root.path().join(name));
            }

            if let Some(path) = scratch {
                cmd.args(["--scratch-path", path]);
            }

            let out = cmd
                .env("EXPECTED_ANSWER", (factor * 19).to_string())
                .env(
                    "CLANG_MODULE_CACHE_PATH",
                    sample.root.path().join("modules"),
                )
                .output()
                .unwrap();

            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).contains("passed"));
        };
        build(1);

        let first_checkout = checkout(&sample);
        let root = first_checkout.join(if scratch.is_some() {
            "pkg/scratch"
        } else {
            "pkg/.build"
        });
        let object = find_artifact(&root, &|s| matches!(s, "Stable.o" | "Stable.swift.o")).unwrap();
        let before = identity(&object);

        build(2);
        assert_eq!(
            checkout(&sample),
            first_checkout,
            "both builds must use the same checkout"
        );
        assert_eq!(identity(&object), before);
    }

    fs::create_dir(sample.repo.join("pkg/scratch")).unwrap();
    fs::write(sample.repo.join("pkg/scratch/local-input"), "new input").unwrap();

    assert_eq!(
        success(
            sample
                .cmd()
                .current_dir(dir)
                .args(["run", "--raw", "--", "cat", "../../scratch/local-input"])
                .output()
                .unwrap()
        ),
        "new input"
    );
}

#[test]
fn cargo_keeps_the_target_directory_selected_by_a_manifest_alias() {
    for args in [
        vec!["-m", "tools/Cargo.toml"],
        vec!["-m=tools/Cargo.toml"],
        vec!["-mtools/Cargo.toml"],
        vec!["--manifest-path", "tools/Cargo.toml"],
    ] {
        let sample = Sample::new(&[
            (
                "tools/Cargo.toml",
                "[package]\nname='probe'\nversion='0.1.0'\nedition='2024'",
            ),
            ("tools/src/main.rs", "fn main() {}"),
        ]);
        success(
            sample
                .cmd()
                .env_remove("CARGO_TARGET_DIR")
                .env_remove("CARGO_BUILD_TARGET_DIR")
                .args(["run", "--", "cargo", "build", "--offline"])
                .args(&args)
                .output()
                .unwrap(),
        );
        let report: Value = serde_json::from_str(&sample.warm(&["explain", "--json"])).unwrap();
        assert_eq!(
            report["reuse"]["retain"],
            serde_json::json!(["tools/target"]),
            "{args:?}: {report}"
        );
    }
}

fn find_artifact(dir: &Path, matches: &impl Fn(&str) -> bool) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            if let Some(path) = find_artifact(&entry.path(), matches) {
                return Some(path);
            }
        } else if matches(&entry.file_name().to_string_lossy()) {
            return Some(entry.path());
        }
    }

    None
}

fn checkout(sample: &Sample) -> PathBuf {
    let report: Value = serde_json::from_str(&sample.warm(&["explain", "--json"])).unwrap();
    report["checkout"].as_str().unwrap().into()
}

fn identity(path: &Path) -> (u64, i64, i64) {
    let meta = fs::metadata(path).unwrap();
    (meta.ino(), meta.mtime(), meta.mtime_nsec())
}
