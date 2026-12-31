use rustix::fs::{Access, AtFlags, CWD, accessat};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufReader, Read, Take},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use warm_core::{config::hash_json, mirror::file_identity};

type Release = BTreeMap<&'static str, &'static str>;

#[derive(Deserialize)]
struct EntryPoint {
    name: String,
    bin: Value,
    #[serde(default)]
    version: Value,
}

pub(super) struct Installation {
    pub(super) path: PathBuf,
    pub(super) identity: Option<Identity>,
}

pub(super) struct Identity {
    pub(super) key: String,
    pub(super) runtime: PathBuf,
    pub(super) platform: &'static str,
    entry: ReleaseFile,
    files: Vec<ReleaseFile>,
}

#[derive(Serialize)]
struct ReleaseFile {
    expected: &'static str,
    version: String,
    path: PathBuf,
}

impl Installation {
    pub(super) fn resolve(
        command: &str,
        cwd: &Path,
        env: &BTreeMap<String, String>,
    ) -> Option<Self> {
        if Path::new(command).file_name()? != "tsc" {
            return None;
        }
        let path = if command.contains('/') {
            let path = cwd.join(command);
            is_executable(&path).then_some(path)?
        } else {
            path_executable(command, cwd, env)?
        };
        let path = path.canonicalize().ok()?;
        if !path.ends_with("typescript/bin/tsc") {
            return None;
        }
        let package = path.parent()?.parent()?;
        let input = open_regular_file(&package.join("package.json").canonicalize().ok()?)?;
        let entry: EntryPoint = serde_json::from_reader(input).ok()?;
        (entry.name == "typescript"
            && matches!(entry.bin["tsc"].as_str(), Some("./bin/tsc" | "bin/tsc")))
        .then(|| Self {
            identity: entry
                .version
                .as_str()
                .and_then(|version| Identity::read(package, version, cwd, env)),
            path: PathBuf::from(command),
        })
    }
}

impl Identity {
    fn read(
        root: &Path,
        version: &str,
        cwd: &Path,
        env: &BTreeMap<String, String>,
    ) -> Option<Self> {
        if ["NODE_OPTIONS", "NODE_PATH"]
            .iter()
            .any(|name| env.contains_key(*name) || std::env::var_os(name).is_some())
        {
            return None;
        }
        let releases: BTreeMap<&str, Release> =
            serde_json::from_str(include_str!("releases.json")).ok()?;
        let release = releases.get(version)?;
        if !root.ends_with("node_modules/typescript")
            || root.join("lib/package.json").try_exists().ok()?
        {
            return None;
        }
        let node = path_executable("node", cwd, env)?;
        let runtime = node.canonicalize().ok()?;
        let platform = platform()?;
        let compiler_file = |file| release_file(release, root, "typescript", file);
        let entry = compiler_file("bin/tsc")?;
        let mut files = vec![compiler_file("package.json")?, compiler_file("lib/tsc.js")?];
        if release.contains_key("typescript/lib/_tsc.js") {
            files.push(compiler_file("lib/_tsc.js")?);
        } else {
            let package = format!("@typescript/typescript-{platform}");
            let native = platform_root(&root.join("lib"), &package)?;
            files.extend([
                compiler_file("lib/getExePath.js")?,
                release_file(release, &native, &package, "package.json")?,
                release_file(release, &native, &package, "lib/tsc")?,
            ]);
        }
        let key = hash_json(&(
            &node,
            &runtime,
            file_identity(&runtime).ok()?,
            &entry,
            &files,
        ))
        .ok()?;
        Some(Self {
            key,
            runtime,
            platform,
            entry,
            files,
        })
    }

    pub(super) fn has_stock_entry(&self) -> bool {
        self.entry.matches()
    }

    pub(super) fn matches_release(&self) -> bool {
        self.files.iter().all(ReleaseFile::matches)
    }
}

impl ReleaseFile {
    fn matches(&self) -> bool {
        checksum(&self.path).as_deref() == Some(self.expected)
    }
}

fn platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("darwin-arm64"),
        ("macos", "x86_64") => Some("darwin-x64"),
        ("linux", "aarch64") => Some("linux-arm64"),
        ("linux", "arm") => Some("linux-arm"),
        ("linux", "x86_64") => Some("linux-x64"),
        _ => None,
    }
}

fn platform_root(lib: &Path, package: &str) -> Option<PathBuf> {
    for parent in lib.ancestors() {
        let candidate = parent.join("node_modules").join(package);
        if candidate.try_exists().ok()? {
            let manifest = candidate.join("package.json").canonicalize().ok()?;
            if manifest.file_name()? != "package.json" {
                return None;
            }
            return Some(manifest.parent()?.to_owned());
        }
    }
    None
}

fn release_file(release: &Release, root: &Path, package: &str, file: &str) -> Option<ReleaseFile> {
    let path = root.join(file);
    if path.canonicalize().ok()? != path {
        return None;
    }
    let relative = format!("{package}/{file}");
    let expected = release.get(relative.as_str())?;
    Some(ReleaseFile {
        expected,
        version: file_identity(&path).ok()?,
        path,
    })
}

fn checksum(path: &Path) -> Option<String> {
    let mut input = open_regular_file(path)?;
    #[cfg(feature = "instrumentation")]
    if path.ends_with("lib/tsc") {
        super::counts::NATIVE_CHECKSUMS.update(|count| count + 1);
    }
    let mut hash = digest_io::IoWrapper(Sha256::new());
    io::copy(&mut input, &mut hash).ok()?;
    Some(hex::encode(hash.0.finalize()))
}

fn open_regular_file(path: &Path) -> Option<Take<BufReader<fs::File>>> {
    let file = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    metadata
        .is_file()
        .then(|| BufReader::new(file).take(metadata.len()))
}

fn path_executable(command: &str, cwd: &Path, env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let search = env.get("PATH").map_or("/usr/bin:/bin", String::as_str);
    std::env::split_paths(search)
        .map(move |dir| cwd.join(dir).join(command))
        .find(|path| is_executable(path))
}

fn is_executable(path: &Path) -> bool {
    path.is_file() && accessat(CWD, path, Access::EXEC_OK, AtFlags::EACCESS).is_ok()
}
