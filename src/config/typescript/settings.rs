use super::State;
use crate::config::{
    hash_json,
    paths::{self, checked, joined, overlaps},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer, de::IgnoredAny};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectSettings<'a> {
    #[serde(borrow)]
    compiler_options: CompilerOptions<'a>,
    #[serde(default)]
    files: Vec<&'a Path>,
    #[serde(default)]
    references: Vec<IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", bound(deserialize = "'de: 'a"))]
struct CompilerOptions<'a> {
    #[serde(default, deserialize_with = "present")]
    incremental: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    out_file: Option<IgnoredAny>,
    composite: Option<bool>,
    #[serde(default)]
    no_emit: bool,
    out_dir: Option<&'a Path>,
    declaration_dir: Option<&'a Path>,
    root_dir: Option<&'a Path>,
    ts_build_info_file: Option<&'a Path>,
}

/// Identifies the outputs Warm can reuse from the compiler's effective project settings.
///
/// # Errors
///
/// Returns an error if the settings leave an output path ambiguous or the path overlaps an input.
pub(super) fn output_layout(checkout: &Path, project: &Path, value: Value) -> Result<State> {
    let project_dir = project.parent().context("Missing project directory")?;
    let settings = ProjectSettings::deserialize(&value)?;
    let options = settings.compiler_options;
    ensure!(
        settings.references.is_empty() && options.out_file.is_none(),
        "Unsupported project"
    );
    ensure!(
        options.incremental.or(options.composite).unwrap_or(false),
        "Nonincremental compiler"
    );

    let no_emit = options.no_emit;
    let output_dir = options.out_dir.map(|path| joined(project_dir, path));
    ensure!(
        no_emit || output_dir.is_some(),
        "Expected a dedicated output directory"
    );

    let build_info = build_info_path(project, project_dir, &options, output_dir.as_deref())?;

    let mut directories = Vec::new();
    if !no_emit {
        directories.extend(output_dir);
        if let Some(path) = options.declaration_dir {
            directories.push(joined(project_dir, path));
        }
        paths::stable_unique(&mut directories);
    }

    let inputs = std::iter::once(project.to_owned()).chain(
        settings
            .files
            .into_iter()
            .map(|path| joined(project_dir, path)),
    );

    for path in inputs {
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

    Ok(State {
        options_key: options_key(checkout, project, value)?,
        build_info,
        output_directories,
        no_emit,
    })
}

fn build_info_path(
    project: &Path,
    project_dir: &Path,
    options: &CompilerOptions<'_>,
    output_dir: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(path) = options.ts_build_info_file {
        return Ok(joined(project_dir, path));
    }

    let beside_project = project.with_extension("tsbuildinfo");
    let Some(output_dir) = output_dir else {
        return Ok(beside_project);
    };

    if let Some(root) = options.root_dir {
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

fn options_key(checkout: &Path, project: &Path, mut value: Value) -> Result<String> {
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

// An explicit null for incremental or outFile cannot establish a reusable compiler layout.
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    field: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(field).map(Some)
}
