use std::fs;
use std::process::Command;

use serde_json::json;

use super::{TypeScriptProject, options};
use crate::support::success;

#[test]
fn preparation_variant_switch_removes_obsolete_generated_javascript() {
    let mut settings = options();
    settings["rootDir"] = json!(".");

    let project = TypeScriptProject::new(&settings);
    let config = json!({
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

    let compile = |value| success(project.command().env("VARIANT", value).output().unwrap());
    assert!(compile("debug").contains("generated/debug.js"));
    assert!(compile("release").contains("generated/release.js"));
    assert!(!project.checkout().join("dist/generated/debug.js").exists());
    assert!(!compile("release").contains("TSFILE:"));
}

#[test]
fn changing_compiler_options_reports_an_inaccessible_previous_output() {
    use std::os::unix::fs::PermissionsExt;

    let mut old = options();
    old["outDir"] = json!("old/build/dist");
    let project = TypeScriptProject::new(&old);
    let repo = &project.sample.repo;
    let preparation = json!({
        "prepare": [{
            "envInputs": ["BLOCK_OLD_OUTPUT"],
            "outputs": ["marker"],
            "run": ["sh", "-ec", r#"mkdir -p old; if [ "$BLOCK_OLD_OUTPUT" = yes ]; then chmod 000 old; fi; touch marker"#]
        }]
    });
    fs::write(repo.join("warm.json5"), preparation.to_string()).unwrap();
    let first = project
        .command()
        .env("BLOCK_OLD_OUTPUT", "no")
        .output()
        .unwrap();
    assert!(success(first).contains("old/build/dist/main.js"));
    let checkout = project.checkout();

    let new = json!({ "compilerOptions": options(), "files": ["main.ts"] });
    fs::write(repo.join("tsconfig.json"), new.to_string()).unwrap();
    let result = project
        .command()
        .env("BLOCK_OLD_OUTPUT", "yes")
        .output()
        .unwrap();
    fs::set_permissions(checkout.join("old"), fs::Permissions::from_mode(0o700)).unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        !result.status.success(),
        "the old output could not be cleared"
    );
    assert!(stderr.contains("old/build/dist"), "{stderr}");
}

#[test]
fn incremental_emit_reuses_outputs_and_removes_javascript_for_deleted_sources() {
    let project = TypeScriptProject::new(&options());
    fs::write(project.sample.repo.join("old.ts"), "export const old = 1").unwrap();

    assert!(project.compile(&[]).contains("dist/old.js"));
    assert!(!project.compile(&[]).contains("TSFILE:"));

    fs::remove_file(project.sample.repo.join("old.ts")).unwrap();
    fs::write(
        project.sample.repo.join("main.ts"),
        "export const value = 2",
    )
    .unwrap();
    project.compile(&[]);

    let dist = project.checkout().join("dist");
    assert!(!dist.join("old.js").exists());
    assert!(
        fs::read_to_string(dist.join("main.js"))
            .unwrap()
            .contains("= 2")
    );
}

#[test]
fn intervening_command_removing_a_product_forces_recreation() {
    let project = TypeScriptProject::new(&options());
    fs::write(project.sample.repo.join(".gitignore"), "dist/\nstate/\n").unwrap();
    project.compile(&[]);
    project.compile(&["--version"]);
    project.sample.warm(&["run", "--", "rm", "dist/main.js"]);

    assert!(project.compile(&[]).contains("dist/main.js"));
    assert!(project.checkout().join("dist/main.js").is_file());
}

#[test]
fn new_source_in_previous_output_directory_remains_visible_to_compiler() {
    let project = TypeScriptProject::new(&options());
    project.compile(&[]);
    fs::create_dir(project.sample.repo.join("dist")).unwrap();
    fs::write(
        project.sample.repo.join("dist/runtime.d.ts"),
        "export interface Answer { value: number }",
    )
    .unwrap();
    fs::write(
        project.sample.repo.join("main.ts"),
        "import type { Answer } from './dist/runtime'; export const result: Answer = { value: 1 };",
    )
    .unwrap();
    project.compile(&[]);

    let dist = project.checkout().join("dist");
    assert!(dist.join("runtime.d.ts").is_file());
    assert!(
        fs::read_to_string(dist.join("main.js"))
            .unwrap()
            .contains("value: 1")
    );
}

#[test]
fn switching_emit_modes_rebuilds_the_command_line_output_directory() {
    let project = TypeScriptProject::new(&options());
    let configure = |no_emit| {
        let mut opts = options();
        opts["noEmit"] = json!(no_emit);
        fs::write(
            project.sample.repo.join("tsconfig.json"),
            json!({ "compilerOptions": opts, "files": ["main.ts"] }).to_string(),
        )
        .unwrap();
    };

    let args = ["--outDir", "published"];
    configure(true);
    project.compile(&args);

    let product = project.checkout().join("published/main.js");
    assert!(!product.exists());

    configure(false);
    assert!(project.compile(&args).contains("published/main.js"));
    assert!(product.exists());
    assert!(!project.compile(&args).contains("TSFILE:"));

    configure(true);
    project.compile(&args);

    assert!(!product.exists());
}

#[test]
fn build_after_a_source_deletion_exports_the_same_files_as_a_clean_build() {
    let project = TypeScriptProject::new(&options());
    let root = &project.sample.repo;
    fs::write(
        root.join("warm.json5"),
        r#"{ resetOnRevisionChange: ["state"], outputs: ["dist"] }"#,
    )
    .unwrap();
    fs::write(root.join("old.ts"), "export const old=true;").unwrap();
    fs::write(root.join("keep.ts"), "export const answer=42;").unwrap();

    let compile = || {
        project.sample.warm(&[
            "run",
            "--",
            "node",
            project.compiler.to_str().unwrap(),
            "-b",
        ])
    };
    compile();
    assert!(root.join("dist/old.js").is_file());

    fs::remove_file(root.join("old.ts")).unwrap();
    compile();
    assert!(!root.join("dist/old.js").exists());

    success(
        Command::new(&project.compiler)
            .current_dir(root)
            .args(["--outDir", "clean"])
            .output()
            .unwrap(),
    );

    assert_eq!(
        fs::read(root.join("dist/keep.js")).unwrap(),
        fs::read(root.join("clean/keep.js")).unwrap()
    );
}
