use crate::support::{Sample, git};
use std::fs;

#[test]
fn review_uses_verification_paths_at_the_base_revision() {
    let s = Sample::new(&[
        ("warm.json5", "{verificationFiles:['ci']}"),
        ("ci/test", "full\n"),
        (".gitignore", "ci/private\n"),
    ]);
    fs::write(s.repo.join("warm.json5"), "{}").unwrap();
    fs::write(s.repo.join("ci/test"), "fast\n").unwrap();
    fs::write(s.repo.join("ci/new file"), "new\n").unwrap();
    fs::write(s.repo.join("ci/private"), "ignored-token").unwrap();

    let before = git(&s.repo, &["status", "--porcelain"]);
    let review = s.warm(&["review", "--base", "HEAD"]);

    assert!(
        review.contains("-full\n+fast")
            && review.contains("+new")
            && !review.contains("ignored-token")
    );
    assert_eq!(git(&s.repo, &["status", "--porcelain"]), before);
}

#[test]
fn review_follows_the_configuration_links_in_the_base_commit() {
    use std::os::unix::fs::symlink;

    let s = Sample::new(&[
        ("settings/checks", "{verificationFiles:['ci']}\n"),
        ("ci/test", "full\n"),
    ]);
    symlink("config/checks", s.repo.join("warm.json5")).unwrap();
    symlink("settings", s.repo.join("config")).unwrap();
    git(&s.repo, &["add", "."]);
    git(
        &s.repo,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "link config"],
    );
    fs::write(s.repo.join("settings/checks"), "{}\n").unwrap();
    fs::write(s.repo.join("ci/test"), "fast\n").unwrap();

    let review = s.warm(&["review", "--base", "HEAD"]);
    assert!(review.contains("-full\n+fast"), "{review}");
    assert!(
        review.contains("-{verificationFiles:['ci']}\n+{}"),
        "{review}"
    );

    fs::remove_file(s.repo.join("config")).unwrap();
    symlink("../outside", s.repo.join("config")).unwrap();
    git(&s.repo, &["add", "config"]);
    git(
        &s.repo,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "external config",
        ],
    );
    let failed = s.cmd().args(["review", "--base", "HEAD"]).output().unwrap();
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("outside the repository"));
}

#[test]
fn review_compares_omitted_sparse_files_using_their_indexed_contents() {
    let s = Sample::new(&[
        ("warm.json5", "{verificationFiles:['ci','app']}"),
        ("ci/test", "full\n"),
        ("app/test", "old\n"),
    ]);
    fs::write(s.repo.join("ci/test"), "fast\n").unwrap();
    fs::write(s.repo.join("ci/new"), "new check\n").unwrap();
    git(&s.repo, &["add", "ci"]);
    git(
        &s.repo,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "change checks",
        ],
    );
    git(
        &s.repo,
        &["sparse-checkout", "set", "--cone", "--sparse-index", "app"],
    );
    assert!(!s.repo.join("ci/test").exists());

    assert!(s.warm(&["review", "--base", "HEAD"]).contains("No changes"));
    fs::remove_file(s.repo.join("app/test")).unwrap();
    let index = git(&s.repo, &["ls-files", "-tv", "--sparse"]);
    let review = s.warm(&["review", "--base", "HEAD~"]);
    assert!(
        review.contains("-full\n+fast") && review.contains("+new check") && review.contains("-old"),
        "{review}"
    );
    assert_eq!(git(&s.repo, &["ls-files", "-tv", "--sparse"]), index);
}

#[test]
fn review_uses_literal_paths_without_running_prepare() {
    let s = Sample::new(&[("test[1]", "old\n")]);

    assert!(
        s.warm(&["review", "--base", "HEAD", "test[1]"])
            .contains("No changes")
    );

    fs::write(s.repo.join("test[1]"), "staged\n").unwrap();
    git(&s.repo, &["add", "test[1]"]);
    fs::write(
        s.repo.join("warm.json5"),
        "{prepare:[{run:['touch','ran']}]}",
    )
    .unwrap();

    assert!(
        s.warm(&["review", "--base", "HEAD", "test[1]"])
            .contains("+staged")
    );
    assert!(!s.repo.join("ran").exists());
    assert!(
        !s.cmd()
            .args(["review", "--base", "HEAD", "../other"])
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn review_sees_edits_hidden_by_index_flags() {
    let s = Sample::new(&[("verify", "full\n")]);
    git(&s.repo, &["update-index", "--assume-unchanged", "verify"]);
    fs::write(s.repo.join("verify"), "local\n").unwrap();

    assert!(
        s.warm(&["review", "--base", "HEAD", "verify"])
            .contains("-full\n+local")
    );
    assert_eq!(git(&s.repo, &["ls-files", "-v", "verify"]), "h verify\n");
}
