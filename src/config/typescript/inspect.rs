use super::State;
use crate::config::paths::{checked, joined};
use crate::{process::group, repo::clear_repository_git_env};
use anyhow::{Context, Result, ensure};
use rustix::process::Signal;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Read,
    os::{
        fd::OwnedFd,
        unix::{fs::PermissionsExt, net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

/// Reads the effective TypeScript settings and identifies incremental outputs inside the checkout.
///
/// # Errors
///
/// Returns an error if the invocation, project file or compiler output cannot identify a supported
/// layout.
pub(super) fn inspect(
    checkout: &Path,
    cwd: &Path,
    command: &[String],
    env: &BTreeMap<String, String>,
) -> Result<State> {
    let project =
        project(cwd, checkout, &command[1..]).context("Unsupported TypeScript invocation")?;
    ensure!(
        project.extension().is_some_and(|s| s == "json")
            && checked(checkout, project.strip_prefix(checkout)?)?
                .symlink_metadata()?
                .is_file(),
        "Invalid project"
    );

    let compiler = compiler(&command[0], cwd, env)?;
    let settings = effective_settings(&compiler, cwd, &command[1..], env)?;
    super::settings::output_layout(checkout, &project, settings)
}

fn project(cwd: &Path, checkout: &Path, args: &[String]) -> Option<PathBuf> {
    let mut iter = args.iter().peekable();
    let mut project = None;

    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "-p" | "--project" => {
                if project.is_some() {
                    return None;
                }
                let path = joined(cwd, next_path(&mut iter)?);
                project = Some(if path.is_dir() {
                    path.join("tsconfig.json")
                } else {
                    path
                });
            }
            "--tsBuildInfoFile" | "--outDir" | "--rootDir" | "--declarationDir" => {
                next_path(&mut iter)?;
            }
            "--incremental"
            | "--composite"
            | "--noEmit"
            | "--declaration"
            | "--declarationMap"
            | "--emitDeclarationOnly"
            | "--sourceMap"
            | "--pretty"
            | "--strict"
            | "--skipLibCheck" => {
                if iter.peek().is_some_and(|v| v.parse::<bool>().is_ok()) {
                    iter.next();
                }
            }
            _ => return None,
        }
    }

    project.or_else(|| {
        cwd.ancestors()
            .take_while(|p| p.starts_with(checkout))
            .map(|p| p.join("tsconfig.json"))
            .find(|p| p.is_file())
    })
}

fn next_path<'a>(args: &mut impl Iterator<Item = &'a String>) -> Option<&'a Path> {
    let value = args.next()?;
    (!value.is_empty() && !value.starts_with(['-', '@'])).then(|| Path::new(value))
}

fn compiler(executable: &str, cwd: &Path, env: &BTreeMap<String, String>) -> Result<PathBuf> {
    ensure!(
        Path::new(executable)
            .file_name()
            .is_some_and(|s| s == "tsc"),
        "Unsupported compiler"
    );

    let candidates = if executable.contains('/') {
        vec![cwd.join(executable)]
    } else {
        std::env::split_paths(
            &env.get("PATH")
                .cloned()
                .unwrap_or_else(|| "/usr/bin:/bin".into()),
        )
        .map(|p| cwd.join(p).join(executable))
        .collect()
    };
    let compiler = candidates
        .iter()
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
        .context("Missing compiler")?
        .canonicalize()?;
    ensure!(
        compiler.ends_with("typescript/bin/tsc"),
        "Compiler is a wrapper"
    );

    let manifest: Value = serde_json::from_reader(std::io::BufReader::new(File::open(
        compiler
            .parent()
            .and_then(Path::parent)
            .context("Missing package")?
            .join("package.json"),
    )?))?;
    ensure!(
        manifest["name"] == "typescript"
            && matches!(
                manifest["bin"]["tsc"].as_str(),
                Some("./bin/tsc" | "bin/tsc")
            ),
        "Unrecognised TypeScript package"
    );

    Ok(compiler)
}

fn effective_settings(
    compiler: &Path,
    cwd: &Path,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> Result<Value> {
    let (stdout, writer) = UnixStream::pair()?;
    let mut command = Command::new(compiler);
    clear_repository_git_env(&mut command)?;

    let mut child = command
        .current_dir(cwd)
        .envs(env)
        .args(args)
        .arg("--showConfig")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(OwnedFd::from(writer))
        .stderr(Stdio::null())
        .spawn()?;

    drop(command);

    let deadline = Instant::now() + Duration::from_secs(3);
    let bytes = read_settings(stdout, deadline);

    if bytes.is_err() {
        let _ = group::send_signal(child.id(), Signal::KILL);
        let _ = child.wait();
    }

    let bytes = bytes?;
    wait_for_compiler(&mut child, deadline)?;

    Ok(serde_json::from_slice(&bytes)?)
}

fn read_settings(mut stdout: UnixStream, deadline: Instant) -> Result<Vec<u8>> {
    const MAX_BYTES: usize = 4 * 1024 * 1024;

    let mut data = Vec::new();
    let mut chunk = [0; 8192];

    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .context("Compiler inspection timed out")?;
        stdout.set_read_timeout(Some(remaining))?;

        let count = stdout.read(&mut chunk)?;
        if count == 0 {
            return Ok(data);
        }
        ensure!(
            data.len() + count <= MAX_BYTES,
            "Compiler settings too large"
        );

        data.extend_from_slice(&chunk[..count]);
    }
}

fn wait_for_compiler(child: &mut Child, deadline: Instant) -> Result<()> {
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "Compiler inspection failed");
            return Ok(());
        }

        if Instant::now() >= deadline {
            let _ = group::send_signal(child.id(), Signal::KILL);
            let _ = child.wait();
            anyhow::bail!("Compiler inspection timed out");
        }

        thread::sleep(Duration::from_millis(10));
    }
}
