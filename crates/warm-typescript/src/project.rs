use super::{
    Outputs,
    compiler::Identity,
    settings::{self, CompilerOptions, PathOption},
};
use serde::{Deserialize, de::IgnoredAny};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use warm_core::config::{
    hash_json,
    paths::{checked, joined},
};
use warm_core::mirror::CheckoutSync;

pub(super) struct Project {
    pub(super) path: PathBuf,
    overrides: CompilerOptions,
}

pub(super) struct ConfigFiles {
    contents_key: String,
    files: Vec<(PathBuf, ProjectFile)>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectFile {
    #[serde(default)]
    compiler_options: CompilerOptions,
    #[serde(default)]
    files: Vec<String>,
    extends: Option<Bases>,
    include: Option<Vec<String>>,
    references: Option<IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Bases {
    One(String),
    Many(Vec<String>),
}

enum Visit {
    Read(PathBuf),
    Finish(PathBuf),
}

impl Project {
    pub(super) fn resolve(cwd: &Path, checkout: &Path, args: &[String]) -> Option<Self> {
        let mut iter = args.iter().peekable();
        let mut project = None;
        let mut overrides = CompilerOptions::default();

        while let Some(flag) = iter.next() {
            match flag.as_str() {
                "-p" | "--project" => {
                    if project.is_some() {
                        return None;
                    }
                    let PathOption::Set(path) = next_path(cwd, &mut iter)? else {
                        continue;
                    };
                    project = Some(if path.is_dir() {
                        path.join("tsconfig.json")
                    } else {
                        path
                    });
                }
                "--tsBuildInfoFile" => {
                    overrides.ts_build_info_file = next_path(cwd, &mut iter)?;
                }
                "--outDir" => overrides.out_dir = next_path(cwd, &mut iter)?,
                "--rootDir" => overrides.root_dir = next_path(cwd, &mut iter)?,
                "--declarationDir" => overrides.declaration_dir = next_path(cwd, &mut iter)?,
                "--incremental" => overrides.incremental = Some(boolean(&mut iter)),
                "--composite" => overrides.composite = Some(boolean(&mut iter)),
                "--noEmit" => overrides.no_emit = Some(boolean(&mut iter)),
                "--declaration"
                | "--declarationMap"
                | "--emitDeclarationOnly"
                | "--sourceMap"
                | "--pretty"
                | "--strict"
                | "--skipLibCheck" => {
                    boolean(&mut iter);
                }
                _ => return None,
            }
        }

        let project = project.or_else(|| {
            cwd.ancestors()
                .take_while(|p| p.starts_with(checkout))
                .map(|p| p.join("tsconfig.json"))
                .find(|p| p.is_file())
        })?;
        Some(Self {
            path: checked_project(checkout, &project)?,
            overrides,
        })
    }

    pub(super) fn same_destinations(&self, other: &Self) -> bool {
        self.overrides.out_dir == other.overrides.out_dir
            && self.overrides.declaration_dir == other.overrides.declaration_dir
            && self.overrides.ts_build_info_file == other.overrides.ts_build_info_file
            && self.overrides.no_emit == other.overrides.no_emit
    }

    pub(super) fn outputs(
        &self,
        checkout: &Path,
        settings: Option<serde_json::Value>,
        identity: Option<&Identity>,
    ) -> Option<(Outputs, Option<ConfigFiles>)> {
        if let Some(settings) = settings {
            let outputs = settings::output_layout(checkout, &self.path, settings).ok()?;
            let inputs = identity.and_then(|_| self.config_files(checkout));
            return Some((outputs, inputs));
        }
        let inputs = self.config_files(checkout)?;
        let outputs = self.declared_layout(checkout, &inputs)?;
        Some((outputs, Some(inputs)))
    }

    fn config_files(&self, checkout: &Path) -> Option<ConfigFiles> {
        #[cfg(feature = "instrumentation")]
        super::counts::CONFIG_READS.update(|count| count + 1);

        let mut pending = vec![Visit::Read(self.path.clone())];
        let mut active = BTreeSet::new();
        let mut configs = BTreeMap::new();
        let mut files = Vec::new();
        while let Some(visit) = pending.pop() {
            let config = match visit {
                Visit::Finish(path) => {
                    active.remove(&path);
                    continue;
                }
                Visit::Read(path) => path,
            };
            if active.contains(&config) {
                return None;
            }
            if configs.contains_key(&config) {
                continue;
            }
            let contents = fs::read_to_string(&config).ok()?;
            let mut file: ProjectFile = json5::from_str(&contents).ok()?;
            configs.insert(config.clone(), hash_json(&contents).ok()?);
            if let Some(bases) = file.extends.take() {
                let root = config.parent()?;
                active.insert(config.clone());
                pending.push(Visit::Finish(config.clone()));
                // Later bases take precedence, so visit them first.
                let names = match bases {
                    Bases::One(name) => vec![name],
                    Bases::Many(names) => names,
                };
                for name in names {
                    let path = compiler_path(&name)?;
                    if !path.starts_with(".") && !path.starts_with("..") {
                        return None;
                    }
                    pending.push(Visit::Read(checked_project(
                        checkout,
                        &joined(root, &path),
                    )?));
                }
            }
            files.push((config, file));
        }
        Some(ConfigFiles {
            contents_key: hash_json(&configs).ok()?,
            files,
        })
    }

    fn declared_layout(&self, checkout: &Path, configs: &ConfigFiles) -> Option<Outputs> {
        let mut options = self.overrides.clone();
        let mut inputs = Vec::new();
        for (config, file) in &configs.files {
            if file.references.is_some() {
                return None;
            }
            let root = config.parent()?;
            options.inherit(root, &file.compiler_options)?;
            for path in &file.files {
                inputs.push(joined(root, &compiler_path(path)?));
            }
            inputs.push(config.clone());
        }
        settings::layout(
            checkout,
            &self.path,
            &options,
            inputs,
            configs.contents_key.clone(),
        )
        .ok()
    }
}

impl ConfigFiles {
    pub(super) fn key(
        &self,
        checkout: &Path,
        state: &Outputs,
        compiler_key: &str,
    ) -> Option<String> {
        if state.no_emit {
            return hash_json(&(&self.contents_key, compiler_key)).ok();
        }
        let mut explicit = false;
        let mut include_dirs = BTreeSet::new();
        for (path, file) in &self.files {
            explicit |= !file.files.is_empty() || file.include.is_some();
            if let Some(patterns) = &file.include {
                if !patterns.iter().all(|pattern| local_pattern(pattern)) {
                    return None;
                }
                if !patterns.is_empty() {
                    include_dirs.insert(path.parent()?);
                }
            }
        }
        if !explicit {
            return None;
        }

        let build_info = checkout.join(state.build_info.as_ref()?);
        let mut names = BTreeSet::new();
        for dir in include_dirs {
            for entry in fs::read_dir(dir).ok()? {
                let entry = entry.ok()?;
                if !entry.file_type().ok()?.is_dir() && entry.path() != build_info {
                    names.insert(entry.path());
                }
            }
        }
        hash_json(&(&self.contents_key, compiler_key, names)).ok()
    }

    pub(super) fn has_fixed_inputs(&self, checkout: &Path, sync: &CheckoutSync) -> bool {
        let mirrored = |path: &Path| {
            path.strip_prefix(checkout)
                .is_ok_and(|name| sync.contains_file(name))
        };

        // Globs can match retained files outside the mirrored inputs.
        if self.files.iter().any(|(path, file)| {
            file.include.is_some() || file.references.is_some() || !mirrored(path)
        }) {
            return false;
        }
        let Some((project, root)) = self.files.first() else {
            return false;
        };
        let Some(dir) = project.parent() else {
            return false;
        };
        !root.files.is_empty()
            && root
                .files
                .iter()
                .all(|name| compiler_path(name).is_some_and(|path| mirrored(&joined(dir, &path))))
    }
}

impl CompilerOptions {
    fn inherit(&mut self, root: &Path, base: &Self) -> Option<()> {
        if base.out_file.is_some() {
            return None;
        }
        self.incremental = self.incremental.or(base.incremental);
        self.composite = self.composite.or(base.composite);
        self.no_emit = self.no_emit.or(base.no_emit);
        for (option, value) in [
            (&mut self.out_dir, &base.out_dir),
            (&mut self.root_dir, &base.root_dir),
            (&mut self.declaration_dir, &base.declaration_dir),
            (&mut self.ts_build_info_file, &base.ts_build_info_file),
        ] {
            if matches!(option, PathOption::Inherit) {
                *option = match value {
                    PathOption::Set(path) => {
                        PathOption::Set(joined(root, &compiler_path(path.to_str()?)?))
                    }
                    PathOption::Cleared => PathOption::Cleared,
                    PathOption::Inherit => continue,
                };
            }
        }
        Some(())
    }
}

// A pattern without a file extension can include an entire directory.
fn local_pattern(pattern: &str) -> bool {
    !pattern.contains(['/', '\\', '$'])
        && Path::new(pattern)
            .extension()
            .is_some_and(|ext| !ext.is_empty())
}

fn checked_project(checkout: &Path, path: &Path) -> Option<PathBuf> {
    let relative = path.strip_prefix(checkout).ok()?;
    let path = checked(checkout, relative).ok()?;
    (path.extension()? == "json" && path.symlink_metadata().ok()?.is_file()).then_some(path)
}

fn compiler_path(value: &str) -> Option<PathBuf> {
    if value.is_empty() || value.contains("${") {
        return None;
    }
    // TypeScript accepts both path separators on Unix.
    Some(PathBuf::from(value.replace('\\', "/")))
}

fn next_path<'a>(cwd: &Path, args: &mut impl Iterator<Item = &'a String>) -> Option<PathOption> {
    let value = args.next()?;
    if value == "null" {
        return Some(PathOption::Cleared);
    }
    if value.starts_with(['-', '@']) {
        return None;
    }
    Some(PathOption::Set(joined(cwd, &compiler_path(value)?)))
}

fn boolean(args: &mut std::iter::Peekable<std::slice::Iter<'_, String>>) -> bool {
    args.next_if(|v| v.parse::<bool>().is_ok())
        .is_none_or(|v| v == "true")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sibling_build_info_file_preserves_the_key_but_a_new_source_changes_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join("tsconfig.json"),
            r#"{
            "compilerOptions": {
                "incremental": true, "outDir": "dist", "tsBuildInfoFile": "project.tsbuildinfo"
            },
            "include": ["*.ts"]
        }"#,
        )
        .unwrap();
        fs::write(root.join("main.ts"), "export const x = 1;").unwrap();
        let project = Project::resolve(root, root, &[]).unwrap();
        let files = project.config_files(root).unwrap();
        let state = project.declared_layout(root, &files).unwrap();
        let key = || files.key(root, &state, "tsc").unwrap();
        let initial = key();
        fs::write(root.join("project.tsbuildinfo"), "{}").unwrap();
        assert_eq!(key(), initial);
        fs::write(root.join("extra.ts"), "export const y = 2;").unwrap();
        assert_ne!(key(), initial);
    }
}
