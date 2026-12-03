use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::json;
use std::{collections::BTreeSet, fmt::Write as _, fs, path::Path, process::Command};

use super::{Build, Policy, Revision, Tool};

const MODULES: usize = 96;

#[derive(PartialEq, Eq, Serialize)]
struct CompilerWork {
    types: u64,
    instantiations: u64,
}

/// Compiler work and obsolete output observed for one TypeScript build.
pub(super) struct Verification {
    work: CompilerWork,
    obsolete_output: bool,
}

#[derive(PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Builds {
    original_build: CompilerWork,
    edited_build: CompilerWork,
}

/// Compiler work for both revisions and the obsolete output status after the edit.
#[derive(PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Results {
    compiler_work: Builds,
    obsolete_output: bool,
}

impl Results {
    /// Collects compiler measurements before and after the edit.
    pub(super) fn new(original: Verification, edited: Verification) -> Self {
        Self {
            compiler_work: Builds {
                original_build: original.work,
                edited_build: edited.work,
            },
            obsolete_output: edited.obsolete_output,
        }
    }
}

/// Writes the TypeScript workload and configuration for a specific revision and cache policy.
///
/// # Errors
///
/// Returns an error if the fixture cannot be generated.
pub(super) fn prepare(root: &Path, revision: Revision, tool: Tool, policy: Policy) -> Result<()> {
    let src = root.join("src");
    fs::create_dir(&src)?;

    let mut main = String::new();
    let mut terms = Vec::with_capacity(MODULES);

    for i in 0..MODULES {
        let mut model = String::new();
        for j in 0..24 {
            writeln!(
                model,
                r#"export interface Model{j} {{ key: "{i}-{j}"; value: number }}
export const item{j} = {{key: "{i}-{j}", value: {i}}} satisfies Model{j};"#
            )?;
        }

        fs::write(src.join(format!("model{i}.ts")), model)?;
        writeln!(
            main,
            r#"import {{item0 as model{i}}} from "./model{i}.js";"#
        )?;
        terms.push(format!("model{i}.value"));
    }

    writeln!(
        main,
        "console.log(\"{}\", {});",
        revision.message(),
        terms.join(" + ")
    )?;
    fs::write(src.join("main.ts"), main)?;
    if tool == Tool::Emit && revision == Revision::Original {
        fs::write(src.join("removed.ts"), "export const old = 1;")?;
    }

    let config = json!({
        "include": ["src/**/*.ts"],
        "compilerOptions": {
            "strict": true,
            "extendedDiagnostics": true,
            "types": [],
            "target": "es2022",
            "module": "commonjs",
            "rootDir": "src",
            "outDir": "dist",
            "tsBuildInfoFile": format!("dist/{}", info_file(tool, policy, revision)),
            "incremental": true,
            "noEmit": tool == Tool::Typecheck,
        }
    });
    fs::write(root.join("tsconfig.json"), serde_json::to_vec(&config)?)?;
    if policy == Policy::Outputs {
        fs::write(
            root.join("warm.json5"),
            r#"{"copyToNewCheckouts":["dist"]}"#,
        )?;
    }

    Ok(())
}

/// Checks incremental build information and emitted files and reads compiler work from the
/// diagnostics.
///
/// # Errors
///
/// Returns an error if the outputs disagree with the expected revision or diagnostics are missing
/// or invalid.
pub(super) fn verify(
    build: &Build,
    revision: Revision,
    tool: Tool,
    policy: Policy,
) -> Result<Verification> {
    let diagnostic = |key: &str| -> Result<u64> {
        let value = build
            .stdout
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .with_context(|| format!("Missing {key} in TypeScript diagnostics"))?;
        Ok(value.trim().parse()?)
    };
    let work = CompilerWork {
        types: diagnostic("Types:")?,
        instantiations: diagnostic("Instantiations:")?,
    };
    let dist = build.checkout.join("dist");
    ensure!(
        dist.join(info_file(tool, policy, revision)).is_file(),
        "Missing TypeScript build info"
    );

    let mut files = BTreeSet::new();
    for entry in fs::read_dir(&dist)? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-UTF-8 output filename"))?;
        if Path::new(&name).extension().is_some_and(|ext| ext == "js") {
            files.insert(name);
        }
    }

    if tool == Tool::Typecheck {
        ensure!(files.is_empty(), "Type check emitted JavaScript: {files:?}");
        return Ok(Verification {
            work,
            obsolete_output: false,
        });
    }

    let obsolete_output = revision == Revision::Feature && files.remove("removed.js");
    ensure!(
        !obsolete_output || policy == Policy::Outputs,
        "Unexpected obsolete output"
    );

    let mut expected: BTreeSet<_> = (0..MODULES).map(|i| format!("model{i}.js")).collect();
    expected.insert("main.js".into());
    if revision == Revision::Original {
        expected.insert("removed.js".into());
    }
    ensure!(
        files == expected,
        "Emitted JavaScript files do not match the project."
    );

    let out = Command::new("node").arg(dist.join("main.js")).output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    ensure!(
        String::from_utf8(out.stdout)?.trim() == format!("{} 4560", revision.message()),
        "Incorrect generated JavaScript"
    );

    Ok(Verification {
        work,
        obsolete_output,
    })
}

fn info_file(tool: Tool, policy: Policy, revision: Revision) -> &'static str {
    if tool == Tool::Typecheck && policy == Policy::Cold && revision == Revision::Original {
        "original.tsbuildinfo"
    } else {
        "state.tsbuildinfo"
    }
}
