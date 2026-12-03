use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

use super::{Build, Policy, Revision, Tool, typescript};

/// Prepares the project and cache settings for the selected tool and revision.
///
/// # Errors
///
/// Returns an error for an unsupported policy or a fixture that cannot be written.
pub(super) fn prepare(tool: Tool, policy: Policy, root: &Path, revision: Revision) -> Result<()> {
    match tool {
        Tool::Typecheck | Tool::Emit => typescript::prepare(root, revision, tool, policy),
        Tool::Swift => {
            if policy != Policy::Out {
                let copy_setting = match policy {
                    Policy::Products => json!(["out/Products", "out/CompilationCache.noindex"]),
                    Policy::Direct | Policy::Cold => json!(false),
                    _ => bail!("Unknown Swift cache policy"),
                };
                configure(root, "swift", Some(&copy_setting))?;
            }

            swift_project(root, revision)
        }
        Tool::Cargo => {
            let copy_setting = (policy == Policy::Entries).then(|| json!("entries"));
            configure(root, "cargo", copy_setting.as_ref())?;
            cargo_project(root, revision)
        }
        Tool::Xcodebuild => {
            let copy_setting =
                (policy == Policy::Selected).then(|| json!(["Build", "CompilationCache.noindex"]));
            configure(root, "xcodebuild", copy_setting.as_ref())
        }
    }
}

fn configure(root: &Path, executable: &str, copy_setting: Option<&Value>) -> Result<()> {
    let profiles: Vec<Value> = json5::from_str(include_str!("../../profiles.json5"))?;
    let mut profile = profiles
        .into_iter()
        .find(|p| p["executable"] == executable)
        .context("Missing bundled profile")?;

    for cache in profile["caches"]
        .as_array_mut()
        .context("Missing cache rules")?
    {
        if let Some(copy_setting) = copy_setting
            && let Some(setting) = cache.get_mut("copyToNewCheckouts")
        {
            setting.clone_from(copy_setting);
        }
    }

    fs::write(
        root.join("warm.json5"),
        serde_json::to_vec(&json!({"profiles": [profile]}))?,
    )?;

    Ok(())
}

fn swift_project(root: &Path, revision: Revision) -> Result<()> {
    fs::create_dir(root.join("Greeter"))?;
    fs::write(
        root.join("Package.swift"),
        r#"// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "Sample",
    targets: [
        .target(name: "Greeter", path: "Greeter"),
        .executableTarget(name: "Sample", dependencies: ["Greeter"], path: "Sources")
    ]
)
"#,
    )?;
    fs::write(
        root.join("Greeter/Greeter.swift"),
        "public func greet(_ name: String) -> String { \"Hello \" + name }\n",
    )?;
    fs::write(
        root.join("Sources/main.swift"),
        format!("import Greeter\nprint(greet(\"{}\"))\n", revision.message()),
    )?;

    Ok(())
}

fn cargo_project(root: &Path, revision: Revision) -> Result<()> {
    fs::create_dir(root.join("src"))?;
    fs::create_dir_all(root.join("shared/src"))?;
    fs::write(
        root.join("Cargo.toml"),
        r#"[package]
name = "sample"
version = "0.1.0"
edition = "2021"

[dependencies]
shared = { path = "shared" }
"#,
    )?;
    fs::write(
        root.join("shared/Cargo.toml"),
        r#"[package]
name = "shared"
version = "0.1.0"
edition = "2021"
"#,
    )?;
    fs::write(
        root.join("shared/src/lib.rs"),
        "pub fn value() -> u32 { 42 }\n",
    )?;
    fs::write(
        root.join("src/main.rs"),
        format!(
            "fn main() {{ println!(\"{} {{}}\", shared::value()); }}\n",
            revision.message()
        ),
    )?;

    Ok(())
}

/// Returns the build arguments for the selected tool in the benchmark checkout.
///
/// # Errors
///
/// Returns an error if the TypeScript compiler path cannot be represented as UTF-8.
pub(super) fn command(tool: Tool, tsc: &Path) -> Result<Vec<String>> {
    let args: &[&str] = match tool {
        Tool::Xcodebuild => &[
            "xcodebuild",
            "-derivedDataPath",
            "DerivedData",
            "-scheme",
            "Sample",
            "-destination",
            "generic/platform=macOS",
            "CODE_SIGNING_ALLOWED=NO",
            "build",
        ],
        Tool::Swift => &["swift", "build"],
        Tool::Cargo => &["cargo", "build", "--offline"],
        Tool::Typecheck | Tool::Emit => &[
            tsc.to_str()
                .context("TypeScript compiler path is not UTF-8")?,
            "-p",
            ".",
        ],
    };
    Ok(args.iter().copied().map(str::to_owned).collect())
}

/// Checks the build against the expected revision and returns compiler measurements for TypeScript
/// builds.
///
/// # Errors
///
/// Returns an error if the executable prints the wrong result or the expected outputs cannot be
/// verified.
pub(super) fn verify(
    tool: Tool,
    policy: Policy,
    build: &Build,
    revision: Revision,
) -> Result<Option<typescript::Verification>> {
    let message = revision.message();
    let (program, expected) = match tool {
        Tool::Typecheck | Tool::Emit => {
            return Ok(Some(typescript::verify(build, revision, tool, policy)?));
        }
        Tool::Xcodebuild => (
            "DerivedData/Build/Products/Debug/Sample",
            message.to_owned(),
        ),
        Tool::Cargo => ("target/debug/sample", format!("{message} 42")),
        Tool::Swift => (".build/debug/Sample", format!("Hello {message}")),
    };

    let out = Command::new(build.checkout.join(program)).output()?;
    ensure!(
        out.status.success(),
        "Sample executable failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let value = String::from_utf8(out.stdout)?;
    ensure!(
        value.trim() == expected,
        "Expected {expected:?}, got {value:?}"
    );

    Ok(None)
}

/// Checks the reported restore paths against the expectations for this tool and cache policy.
///
/// # Errors
///
/// Returns an error for an unexpected policy or set of restored caches.
pub(super) fn check_restored_caches(tool: Tool, policy: Policy, restored: &[String]) -> Result<()> {
    if matches!(tool, Tool::Cargo | Tool::Xcodebuild) {
        ensure!(
            restored.is_empty() == (policy == Policy::Direct),
            "Unexpected restored cache paths: {restored:?}"
        );
        return Ok(());
    }

    let expected: &[&str] = match policy {
        Policy::Direct | Policy::Cold => &[],
        Policy::Out => &[".build/out"],
        Policy::Products => &[".build/out/CompilationCache.noindex", ".build/out/Products"],
        Policy::BuildInfo => &["dist/state.tsbuildinfo"],
        Policy::Outputs => &["dist"],
        _ => bail!("Unexpected cache policy"),
    };

    let mut actual: Vec<_> = restored.iter().map(String::as_str).collect();
    actual.sort_unstable();
    ensure!(
        actual == expected,
        "Expected restored cache paths {expected:?}, got {actual:?}"
    );

    Ok(())
}
