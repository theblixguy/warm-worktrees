use super::project;
use crate::support::{git, git_environment, success};
use std::fs;

#[test]
fn unstaged_attributes_cannot_change_checkout_bytes() {
    let sample = project(&[("src/.gitattributes", ""), ("src/file", "hello\n")]);
    fs::write(sample.repo.join("src/.gitattributes"), "file text\n").unwrap();
    fs::write(sample.repo.join("src/file"), "hello\r\n").unwrap();

    git(&sample.repo, &["worktree", "add", "../native", "HEAD"]);
    sample.warm(&["worktree", "add", "../edit", "HEAD"]);
    let root = sample.root.path();
    for name in ["src/.gitattributes", "src/file"] {
        assert_eq!(
            fs::read(root.join("edit").join(name)).unwrap(),
            fs::read(root.join("native").join(name)).unwrap(),
            "{name}"
        );
    }
}

#[test]
fn conditional_line_endings_match_a_native_checkout_of_the_same_branch() {
    let sample = project(&[("file", "one\ntwo\n")]);
    let source = &sample.repo;
    fs::write(
        source.join(".git/windows.config"),
        "[core]\nautocrlf = true\n",
    )
    .unwrap();
    git(
        source,
        &[
            "config",
            "includeIf.onbranch:windows.path",
            "windows.config",
        ],
    );
    git(source, &["branch", "windows"]);
    git(source, &["worktree", "add", "../native", "windows"]);
    let expected = fs::read(sample.root.path().join("native/file")).unwrap();
    assert_eq!(expected, b"one\r\ntwo\r\n");
    git(source, &["worktree", "remove", "../native"]);
    sample.warm(&["worktree", "add", "../edit", "windows"]);
    assert_eq!(
        fs::read(sample.root.path().join("edit/file")).unwrap(),
        expected
    );
}

#[test]
fn checkout_accepts_non_utf8_index_paths_and_attribute_values() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let sample = project(&[("file", "hello\n")]);
    let source = &sample.repo;
    fs::write(
        source.join(".gitattributes"),
        b"file text eol=crlf custom=\xff\n",
    )
    .unwrap();
    git(source, &["add", ".gitattributes"]);
    git(
        source,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "set attributes",
        ],
    );
    let raw_name = OsStr::from_bytes(b"invalid-\xff");
    let blob = git(source, &["rev-parse", "HEAD:file"]);
    success(
        git_environment::command("git")
            .current_dir(source)
            .args([
                "update-index",
                "--add",
                "--cacheinfo",
                "100644",
                blob.trim(),
            ])
            .arg(raw_name)
            .output()
            .unwrap(),
    );
    #[cfg(target_os = "linux")]
    git(
        source,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "add raw path",
        ],
    );
    sample.warm(&["worktree", "add", "../edit"]);
    let target = sample.root.path().join("edit");
    #[cfg(target_os = "linux")]
    assert_eq!(fs::read(target.join(raw_name)).unwrap(), b"hello\n");
    assert_eq!(fs::read(target.join("file")).unwrap(), b"hello\r\n");
    assert_eq!(git(&target, &["status", "--porcelain"]), "");
}

#[test]
fn worktree_add_applies_the_target_revisions_line_endings() {
    let sample = project(&[
        (".gitattributes", "*.txt text eol=lf\n"),
        ("a.txt", "one\n"),
    ]);
    let source = &sample.repo;
    git(source, &["switch", "-qc", "windows"]);
    fs::write(source.join(".gitattributes"), "*.txt text eol=crlf\n").unwrap();
    git(
        source,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qam",
            "change line endings",
        ],
    );
    git(source, &["switch", "-q", "main"]);
    sample.warm(&["worktree", "add", "../second", "windows"]);
    let target = sample.root.path().join("second");
    assert_eq!(fs::read(target.join("a.txt")).unwrap(), b"one\r\n");
    assert_eq!(fs::read(source.join("a.txt")).unwrap(), b"one\n");
}

#[test]
fn checkout_handles_literal_paths_and_target_attributes_in_large_directories() {
    let sample = project(&[(".gitattributes", "*.txt text eol=crlf\n")]);
    let dir = sample.repo.join("src");
    fs::create_dir(&dir).unwrap();
    for n in 0..160 {
        fs::write(dir.join(format!("file {n}")), n.to_string()).unwrap();
    }
    let special = "src/line\nbreak\t[1].txt";
    fs::write(sample.repo.join(special), "one\n").unwrap();
    git(&sample.repo, &["add", "src"]);
    git(
        &sample.repo,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "add files"],
    );
    fs::write(dir.join("file 73"), "99").unwrap();

    sample.warm(&["worktree", "add", "../other"]);
    let checkout = sample.root.path().join("other");
    assert_eq!(fs::read(checkout.join(special)).unwrap(), b"one\r\n");
    assert_eq!(fs::read(checkout.join("src/file 73")).unwrap(), b"73");
    assert_eq!(git(&checkout, &["status", "--porcelain"]), "");
}
