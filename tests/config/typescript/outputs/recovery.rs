use super::{assert_clean_emit, run, unresolved_project, variant, variant_project};
use crate::support::success;
use crate::typescript::{TypeScriptProject, options};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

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
fn failed_inspection_preserves_the_released_build_record_format() {
    let project = variant_project();
    let mut command = project.controlled_compiler();
    variant(&mut command, "debug", "fail");
    let record = build_record(&project);
    let compiler = &record["typescript"];
    let invocation: Value = serde_json::from_str(compiler["invocation"].as_str().unwrap()).unwrap();
    let executable = Path::new(command.get_args().last().unwrap());
    assert_eq!(invocation, json!(["", [executable]]));

    let key = compiler["state"]["optionsKey"].as_str().unwrap();
    assert_eq!(key.len(), 64);
    assert!(key.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(
        compiler["state"],
        json!({
            "optionsKey": key,
            "buildInfo": "state/build.data",
            "outputDirectories": ["dist"],
            "noEmit": false
        })
    );

    let unresolved = unresolved_project();
    run(unresolved.controlled_compiler().env("INSPECTION", "fail"));
    assert!(build_record(&unresolved)["typescript"].is_null());
}

#[test]
fn pool_listing_and_builds_validate_saved_compiler_state_before_reuse() {
    let project = TypeScriptProject::new(&options());
    run(project
        .command_with_settings(&[])
        .env("INSPECTION", "normal"));
    let record = project
        .sample
        .repo
        .join(".git/warm/build-1.last-build.json");
    let valid = build_record(&project);
    assert_eq!(valid["typescript"]["origin"], "verified");
    let product = project.checkout().join("dist/main.js");
    let original = fs::read(&product).unwrap();
    for (key, value) in [("buildInfo", "../main.ts"), ("optionsKey", "invalid")] {
        let mut bad = valid.clone();
        bad["typescript"]["state"][key] = json!(value);
        fs::write(&record, bad.to_string()).unwrap();
        for args in [&["pool", "list", "--json"][..], &["run", "--", "true"]] {
            let result = project.sample.cmd().args(args).output().unwrap();
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(
                !result.status.success() && error.contains("build-1.last-build.json"),
                "{error}"
            );
            assert_eq!(fs::read(&product).unwrap(), original);
        }
    }
    fs::write(record, valid.to_string()).unwrap();
    project.sample.warm(&["pool", "list", "--json"]);
}

#[test]
fn duplicate_compiler_fields_stop_listing_and_building_before_reuse() {
    let project = TypeScriptProject::new(&options());
    run(&mut project.command_with_settings(&[]));
    let record = project
        .sample
        .repo
        .join(".git/warm/build-1.last-build.json");
    let valid = fs::read_to_string(&record).unwrap();
    for (key, invalid) in [
        ("typescript", "{}"),
        ("optionsKey", r#""invalid""#),
        ("buildInfo", r#""../main.ts""#),
    ] {
        let field = format!(r#""{key}":"#);
        let duplicate = valid.replacen(&field, &format!("{field}{invalid},{field}"), 1);
        fs::write(&record, &duplicate).unwrap();
        for args in [&["pool", "list", "--json"][..], &["run", "--", "true"]] {
            let result = project.sample.cmd().args(args).output().unwrap();
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(
                !result.status.success() && error.contains("build-1.last-build.json"),
                "{key}: {error}"
            );
            assert_eq!(fs::read_to_string(&record).unwrap(), duplicate);
        }
    }
}

#[test]
fn incomplete_incremental_outputs_are_rebuilt_before_delivery() {
    for inspection in ["stock", "normal", "timeout"] {
        let project = TypeScriptProject::new(&options());
        let repo = &project.sample.repo;
        let mut settings = options();
        settings["sourceMap"] = json!(true);
        settings["rootDir"] = json!(".");
        fs::create_dir(repo.join("src")).unwrap();
        fs::rename(repo.join("main.ts"), repo.join("src/main.ts")).unwrap();
        fs::write(
            repo.join("tsconfig.json"),
            json!({"compilerOptions": settings,"files":["src/main.ts"]}).to_string(),
        )
        .unwrap();
        fs::write(repo.join("warm.json5"), "{outputs:['dist']}").unwrap();
        let mut command = if inspection == "stock" {
            project.command()
        } else {
            project.command_with_settings(&[])
        };
        let product = Path::new("dist/src/main.js");
        run(&mut command);
        let checkout = project.checkout();
        let expected = fs::read(repo.join(product)).unwrap();
        assert!(!run(&mut command).contains("TSFILE:"));
        fs::remove_file(checkout.join(product)).unwrap();
        assert!(checkout.join(product.with_extension("js.map")).exists());
        assert!(run(command.env("INSPECTION", inspection)).contains("dist/src/main.js"));
        if inspection == "timeout" {
            assert!(project.sample.warm(&["explain"]).contains("timed out"));
        }
        assert_eq!(project.checkout(), checkout);
        if inspection == "stock" {
            assert_eq!(fs::read(repo.join(product)).unwrap(), expected);
            fs::write(checkout.join(product), vec![b'x'; expected.len()]).unwrap();
            run(&mut command);
        }
        for root in [repo, &checkout] {
            assert_eq!(fs::read(root.join(product)).unwrap(), expected);
        }
    }
}

#[test]
fn missing_output_inventory_forces_a_clean_build() {
    let project = TypeScriptProject::new(&options());
    let repo = &project.sample.repo;
    fs::write(repo.join("warm.json5"), "{poolSize:1, outputs:['dist']}").unwrap();
    fs::write(repo.join(".gitignore"), "dist/\nstate/\n").unwrap();
    project.compile(&["--sourceMap", "true"]);
    let checkout = project.checkout();
    assert!(repo.join("dist/main.js.map").is_file());
    fs::remove_file(repo.join(".git/warm/build-1.outputs.json.zst")).unwrap();
    project.compile(&["--sourceMap", "false"]);
    assert_eq!(project.checkout(), checkout);
    for root in [repo, &checkout] {
        assert_clean_emit(&project, &root.join("dist"));
    }
}

fn build_record(project: &TypeScriptProject) -> Value {
    let path = project
        .sample
        .repo
        .join(".git/warm/build-1.last-build.json");
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
