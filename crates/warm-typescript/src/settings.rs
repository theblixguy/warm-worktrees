use super::Outputs;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer, de::IgnoredAny};
use serde_json::Value;
use std::path::{Path, PathBuf};
use warm_core::config::{
    hash_json,
    paths::{self, checked, joined, overlaps},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectSettings<'a> {
    compiler_options: CompilerOptions,
    #[serde(borrow, default)]
    files: Vec<&'a Path>,
    #[serde(default)]
    references: Vec<IgnoredAny>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CompilerOptions {
    #[serde(default, deserialize_with = "present")]
    pub(super) incremental: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    pub(super) out_file: Option<IgnoredAny>,
    #[serde(default, deserialize_with = "present")]
    pub(super) composite: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    pub(super) no_emit: Option<bool>,
    #[serde(default)]
    pub(super) out_dir: PathOption,
    #[serde(default)]
    pub(super) declaration_dir: PathOption,
    #[serde(default)]
    pub(super) root_dir: PathOption,
    #[serde(default)]
    pub(super) ts_build_info_file: PathOption,
}

#[derive(Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub(super) enum PathOption {
    #[default]
    #[serde(skip)]
    Inherit,
    Cleared,
    Set(PathBuf),
}

impl PathOption {
    fn path(&self) -> Option<&Path> {
        match self {
            Self::Set(path) => Some(path),
            Self::Cleared | Self::Inherit => None,
        }
    }
}

pub(super) fn output_layout(checkout: &Path, project: &Path, mut value: Value) -> Result<Outputs> {
    let key = options_key(checkout, project, &mut value)?;
    let settings = ProjectSettings::deserialize(&value)?;
    ensure!(settings.references.is_empty(), "Unsupported project");
    let project_dir = project.parent().context("Missing project directory")?;
    let inputs = settings.files.iter().map(|path| joined(project_dir, path));
    layout(checkout, project, &settings.compiler_options, inputs, key)
}

pub(super) fn layout(
    checkout: &Path,
    project: &Path,
    options: &CompilerOptions,
    inputs: impl IntoIterator<Item = PathBuf>,
    options_key: String,
) -> Result<Outputs> {
    let project_dir = project.parent().context("Missing project directory")?;
    ensure!(options.out_file.is_none(), "Unsupported project");
    ensure!(
        options.incremental.or(options.composite).unwrap_or(false),
        "Nonincremental compiler"
    );

    let no_emit = options.no_emit.unwrap_or(false);
    let output_dir = options.out_dir.path().map(|path| joined(project_dir, path));
    ensure!(
        no_emit || output_dir.is_some(),
        "Expected a dedicated output directory"
    );

    let build_info = build_info_path(project, project_dir, options, output_dir.as_deref())?;

    let mut directories = Vec::new();
    if !no_emit {
        directories.extend(output_dir);
        if let Some(path) = options.declaration_dir.path() {
            directories.push(joined(project_dir, path));
        }
        paths::stable_unique(&mut directories);
    }

    for path in std::iter::once(project.to_owned()).chain(inputs) {
        ensure!(
            !directories
                .iter()
                .chain(std::iter::once(&build_info))
                .any(|output| overlaps(output, &path)),
            "Output overlaps compiler input"
        );
    }

    let relative_path = |path: &Path| -> Result<PathBuf> {
        let relative = path.strip_prefix(checkout)?;
        checked(checkout, relative)?;
        Ok(relative.to_owned())
    };
    let build_info = relative_path(&build_info)?;
    let output_directories = directories
        .iter()
        .map(|path| relative_path(path))
        .collect::<Result<Vec<_>>>()?;

    Ok(Outputs {
        options_key,
        build_info: Some(build_info),
        output_directories,
        no_emit,
    })
}

fn build_info_path(
    project: &Path,
    project_dir: &Path,
    options: &CompilerOptions,
    output_dir: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(path) = options.ts_build_info_file.path() {
        return Ok(joined(project_dir, path));
    }

    let beside_project = project.with_extension("tsbuildinfo");
    let Some(output_dir) = output_dir else {
        return Ok(beside_project);
    };

    if let Some(root) = options.root_dir.path() {
        let root = joined(project_dir, root);
        return Ok(joined(output_dir, &relative(&root, &beside_project)?));
    }

    Ok(output_dir.join(
        beside_project
            .file_name()
            .context("Missing project filename")?,
    ))
}

fn relative(from: &Path, to: &Path) -> Result<PathBuf> {
    let common = from
        .ancestors()
        .find(|p| to.starts_with(p))
        .context("Unrelated paths")?;
    let mut p = PathBuf::new();

    for _ in from.strip_prefix(common)?.components() {
        p.push("..");
    }

    p.push(to.strip_prefix(common)?);
    Ok(p)
}

fn options_key(checkout: &Path, project: &Path, value: &mut Value) -> Result<String> {
    if let Some(excluded) = value["exclude"].as_array_mut() {
        for entry in excluded {
            if let Some(s) = entry.as_str()
                && Path::new(s).starts_with(checkout)
            {
                *entry = serde_json::json!([
                    s.trim_prefix(checkout.to_str().context("Invalid checkout path")?)
                ]);
            }
        }
    }

    hash_json(&(project.strip_prefix(checkout)?, value))
}

// An explicit null can override an inherited option.
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    field: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(field).map(Some)
}
