use super::{Config, Output, Profiles};
use crate::repo::{Repo, source_files::SourceFiles};
use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

static EMPTY: Profiles = Profiles::new("[]", &[]);

#[test]
fn cleanup_is_atomic_on_rejection_and_rechecks_checkout_parents() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let checkout = temp.path().join("checkout");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&checkout).unwrap();
    fs::write(source.join("main.rs"), "source").unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "main.rs"],
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--no-gpg-sign",
            "-qm",
            "initial",
        ],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&source)
                .status()
                .unwrap()
                .success()
        );
    }
    let repo = Repo::open(&EMPTY, &source).unwrap();
    let config = Config::load(&repo).unwrap();
    let mut files = SourceFiles::new(&repo.source);
    let mut plan = config
        .plan(&checkout, &repo, &["true".into()], &mut files)
        .unwrap();
    let output = Path::new("out");
    fs::write(checkout.join(output), "original").unwrap();
    assert!(
        !plan
            .approve([Output::File(output), Output::File(Path::new("main.rs"))].into_iter())
            .unwrap()
    );
    assert!(plan.clear_file(output).is_err());
    assert!(plan.reset_output(output).is_err());
    assert!(plan.retain_output(output).is_err());
    assert!(plan.snapshot("sample", "key", vec![output.into()]).is_err());
    assert_eq!(fs::read(checkout.join(output)).unwrap(), b"original");

    let nested = Path::new("link/main.rs");
    assert!(
        plan.approve([Output::File(output), Output::File(nested)].into_iter())
            .unwrap()
    );
    symlink(&source, checkout.join("link")).unwrap();
    assert!(plan.clear_file(nested).is_err());
    assert_eq!(fs::read(source.join("main.rs")).unwrap(), b"source");
    plan.clear_file(output).unwrap();
    assert!(!checkout.join(output).exists());

    let subdir = Path::new("out/sub");
    fs::create_dir_all(checkout.join(subdir)).unwrap();
    fs::write(checkout.join("out/keep"), "keep").unwrap();
    plan.compiler = Some(&super::Compiler {
        name: "sample",
        launcher: None,
        load: |_| anyhow::bail!("No saved state"),
    });
    assert!(
        plan.approve([Output::Directory(output)].into_iter())
            .unwrap()
    );
    plan.track_outputs(&[output.into()]).unwrap();
    fs::write(checkout.join("out/sub/generated"), "old").unwrap();
    fs::create_dir_all(&repo.state).unwrap();
    let id = String::from("build-1").try_into().unwrap();
    plan.save_outputs(&id).unwrap();
    assert!(plan.clear_unchanged(subdir).is_err());
    assert!(
        plan.approve([Output::Directory(subdir)].into_iter())
            .unwrap()
    );
    plan.clear_unchanged(subdir).unwrap();
    assert!(!checkout.join("out/sub/generated").exists());
    assert!(checkout.join(subdir).is_dir());
    assert_eq!(fs::read(checkout.join("out/keep")).unwrap(), b"keep");
}
