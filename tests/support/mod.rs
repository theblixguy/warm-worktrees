pub(crate) mod git_environment;

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::TempDir;

pub(crate) struct Sample {
    pub(crate) repo: PathBuf,
    pub(crate) root: TempDir,
}

impl Sample {
    pub(crate) fn new(files: &[(&str, &str)]) -> Self {
        Self::in_directory(tempfile::tempdir().unwrap(), files)
    }

    pub(crate) fn in_directory(root: TempDir, files: &[(&str, &str)]) -> Self {
        let repo = root.path().canonicalize().unwrap().join("source");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-qb", "main"]);
        git(&repo, &["config", "user.name", "Warm"]);
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        for (name, value) in files {
            let path = repo.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, value).unwrap();
        }

        git(&repo, &["add", "."]);
        git(
            &repo,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "initial",
                "--allow-empty",
            ],
        );
        Self { repo, root }
    }

    pub(crate) fn cmd(&self) -> Command {
        let mut cmd = git_environment::command(env!("CARGO_BIN_EXE_warm"));
        cmd.current_dir(&self.repo)
            .env("WARM_HOME", self.root.path().join("machine"));
        cmd
    }

    pub(crate) fn warm(&self, args: &[&str]) -> String {
        success(self.cmd().args(args).output().unwrap())
    }
}

pub(crate) fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

pub(crate) fn git(cwd: &Path, args: &[&str]) -> String {
    success(
        git_environment::command("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap(),
    )
}
