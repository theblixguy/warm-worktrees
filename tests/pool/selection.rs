use std::fs;
use std::path::Path;

use super::{Project, git, success};

#[test]
fn reservation_prefers_revision_then_source_checkout() {
    let project = Project::new("repository");
    project.configure("{poolSize: 2}");

    let other = project.dir.path().canonicalize().unwrap().join("other");
    git(
        &project.root,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            other.to_str().unwrap(),
            "HEAD",
        ],
    );

    let args = ["run", "--raw", "--", "pwd"];
    let first = project.warm(&args);
    let file = fs::File::open(project.state("build-1.lock")).unwrap();
    file.lock().unwrap();

    let second = success(project.invoke(&other, &args));
    drop(file);

    assert_ne!(first, second);
    assert_eq!(success(project.invoke(&other, &args)), second);
    assert_eq!(project.warm(&args), first);

    git(&other, &["commit", "--allow-empty", "-qm", "third"]);
    assert_eq!(success(project.invoke(&other, &args)), second);

    let head = git(&other, &["rev-parse", "HEAD"]);
    git(&project.root, &["switch", "--detach", &head]);

    assert_eq!(project.warm(&args), second);
}

#[test]
fn checkout_selection_matches_lockfile_and_arguments() {
    let project = Project::new("repository");
    project.configure(
        "{
            poolSize: 2,
            profiles: [{
                executable: 'sh',
                checkoutInputs: ['deps.lock'],
                caches: [{directory: 'cache'}],
            }],
        }",
    );

    let second = project.other_worktree("second");
    let third = project.other_worktree("third");
    let script = r#"
        if test -f cache/product; then
            cat cache/product
        else
            echo cold
        fi
        mkdir -p cache
        cat deps.lock > cache/product
        echo "$0" >> cache/product
    "#;
    let build = |worktree: &Path, variant| {
        let args = ["run", "--raw", "--", "sh", "-ec", script, variant];
        success(project.invoke(worktree, &args))
    };

    fs::write(project.root.join("deps.lock"), "old").unwrap();
    assert_eq!(build(&project.root, "debug"), "cold");

    let lock = fs::File::open(project.state("build-1.lock")).unwrap();
    lock.lock().unwrap();
    fs::write(second.join("deps.lock"), "new").unwrap();
    assert_eq!(build(&second, "debug"), "cold");

    drop(lock);
    fs::write(third.join("deps.lock"), "new").unwrap();
    assert_eq!(build(&third, "debug"), "newdebug");

    fs::write(third.join("deps.lock"), "old").unwrap();
    assert_eq!(build(&third, "release"), "newdebug");

    let fourth = project.other_worktree("fourth");
    fs::write(fourth.join("deps.lock"), "old").unwrap();

    assert_eq!(build(&fourth, "release"), "oldrelease");
}
