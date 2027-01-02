use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

use super::{Build, Policy, Revision, Tool, typescript};

pub(super) fn prepare(tool: Tool, policy: Policy, root: &Path, revision: Revision) -> Result<()> {
    match policy {
        Policy::Target => configure(root, "cargo", json!(true))?,
        Policy::Entries => configure(root, "cargo", json!("entries"))?,
        Policy::Out => configure(root, "swift", json!(["out"]))?,
        Policy::Products => configure(
            root,
            "swift",
            json!(["out/Products", "out/CompilationCache.noindex"]),
        )?,
        Policy::Selected => configure(
            root,
            "xcodebuild",
            json!(["Build", "CompilationCache.noindex"]),
        )?,
        Policy::Cold if tool == Tool::Swift => configure(root, "swift", json!(false))?,
        Policy::Direct | Policy::Default | Policy::Cold | Policy::BuildInfo | Policy::Outputs => (),
    }

    match tool {
        Tool::Typecheck | Tool::Emit => typescript::prepare(root, revision, tool, policy),
        Tool::Swift => swift_project(root, revision),
        Tool::Cargo => cargo_project(root, revision),
        Tool::Xcodebuild => Ok(()),
    }
}

fn configure(root: &Path, executable: &str, copy_setting: Value) -> Result<()> {
    let profiles: Vec<Value> = json5::from_str(include_str!("../../profiles.json5"))?;
    let mut profile = profiles
        .into_iter()
        .find(|p| p["executable"] == executable)
        .context("Missing bundled profile")?;

    let cache = profile["caches"]
        .as_array_mut()
        .context("Missing cache rules")?
        .iter_mut()
        .find(|cache| cache["directory"].is_string())
        .context("Missing default cache directory")?;
    cache["copyToNewCheckouts"] = copy_setting;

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

pub(super) fn check_restored_caches(
    tool: Tool,
    policy: Policy,
    original: &Path,
    restored: &[String],
) -> Result<()> {
    if tool == Tool::Xcodebuild || policy == Policy::Entries {
        ensure!(
            restored.is_empty() == (policy == Policy::Direct),
            "Unexpected restored cache paths: {restored:?}"
        );
        return Ok(());
    }

    let expected: &[&str] = match policy {
        Policy::Default if tool == Tool::Swift => &[
            ".build/out/CompilationCache.noindex",
            ".build/out/ModuleCache.noindex",
            ".build/out/SDKExplicitPrecompiledModules",
            ".build/out/SDKStatCaches.noindex",
        ],
        Policy::Direct | Policy::Cold | Policy::Default => &[],
        Policy::Target => &["target"],
        Policy::Out => &[".build/out"],
        Policy::Products => &[".build/out/CompilationCache.noindex", ".build/out/Products"],
        Policy::BuildInfo => &["dist/state.tsbuildinfo"],
        Policy::Outputs => &["dist"],
        _ => bail!("Unexpected cache policy"),
    };

    let expected: Vec<_> = expected
        .iter()
        .copied()
        .filter(|path| tool != Tool::Swift || original.join(path).is_dir())
        .collect();
    let mut actual: Vec<_> = restored.iter().map(String::as_str).collect();
    actual.sort_unstable();
    ensure!(
        actual == expected,
        "Expected restored cache paths {expected:?}, got {actual:?}"
    );

    Ok(())
}
