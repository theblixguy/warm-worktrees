mod incremental;
mod inspection;
mod launchers;
mod ownership;
mod recovery;
mod switching;

use crate::support::success;
use crate::typescript::{TypeScriptProject, options};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn assert_clean_emit(project: &TypeScriptProject, actual: &Path) {
    let checkout = project.checkout();
    run(Command::new(&project.compiler)
        .current_dir(&checkout)
        .args(["--outDir", "clean", "--tsBuildInfoFile", "clean.state"]));
    let diff = Command::new("diff")
        .arg("-r")
        .arg(checkout.join("clean"))
        .arg(actual)
        .output()
        .unwrap();
    assert!(diff.status.success(), "{diff:?}");
}

fn unresolved_project() -> TypeScriptProject {
    let project = project_with_implicit_build_info();
    let repo = &project.sample.repo;
    fs::rename(repo.join("tsconfig.json"), repo.join("base.json")).unwrap();
    fs::write(repo.join("tsconfig.json"), r#"{"extends":"./base"}"#).unwrap();
    project
}

fn variant(command: &mut Command, name: &str, inspection: &str) -> String {
    run(command.env("VARIANT", name).env("INSPECTION", inspection))
}

fn run(command: &mut Command) -> String {
    success(command.output().unwrap())
}

fn project_with_implicit_build_info() -> TypeScriptProject {
    let mut settings = options();
    settings.as_object_mut().unwrap().remove("tsBuildInfoFile");
    TypeScriptProject::new(&settings)
}

fn variant_project() -> TypeScriptProject {
    variant_project_with(options())
}

fn variant_project_with(mut settings: Value) -> TypeScriptProject {
    settings["rootDir"] = json!(".");

    let project = TypeScriptProject::new(&settings);
    let config = json!({
        "retain": ["cache"],
        "prepare": [
            {
                "inputs": ["generate"],
                "envInputs": ["VARIANT"],
                "outputs": ["generated"],
                "run": ["sh", "generate"]
            }
        ]
    });
    fs::write(project.sample.repo.join("warm.json5"), config.to_string()).unwrap();
    fs::write(
        project.sample.repo.join("main.ts"),
        "export { value } from './generated/entry';",
    )
    .unwrap();
    fs::write(
        project.sample.repo.join("generate"),
        r#"set -eu
mkdir -p generated
rm -f generated/debug.ts generated/release.ts
echo "export const value = '$VARIANT'" > "generated/$VARIANT.ts"
echo "export { value } from './$VARIANT'" > generated/entry.ts
"#,
    )
    .unwrap();

    project
}
