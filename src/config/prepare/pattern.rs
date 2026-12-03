use super::{checked, metadata, paths};
use anyhow::Result;
use ferralk_glob::{PatternOptions, PatternSet};
use std::path::{Path, PathBuf};

/// A preparation input expressed as a literal path or a glob relative to the checkout.
pub(super) struct Pattern {
    pub(super) name: PathBuf,
    pub(super) matcher: Option<PatternSet>,
    pub(super) base: PathBuf,
}

impl Pattern {
    /// Compiles a preparation input and identifies the literal directory prefix used to narrow its
    /// search.
    ///
    /// # Errors
    ///
    /// Returns an error if the glob cannot be compiled.
    pub(super) fn new(name: &Path) -> Result<Self> {
        let mut base = PathBuf::new();
        let mut wildcard = false;

        for component in name {
            if component
                .to_string_lossy()
                .contains(['*', '?', '[', '{', '(', '\\'])
            {
                wildcard = true;
                break;
            }

            base.push(component);
        }

        let matcher = wildcard.then(|| compile_glob(name)).transpose()?;
        Ok(Self {
            name: name.to_owned(),
            base,
            matcher,
        })
    }

    /// Checks whether the input includes the path by name, directory ancestry or glob match.
    pub(super) fn matches(&self, p: &Path) -> bool {
        p.starts_with(&self.name)
            || self
                .matcher
                .as_ref()
                .is_some_and(|m| m.is_match_glob_path(p.as_os_str().as_encoded_bytes()))
    }

    /// Checks whether a generator's output can supply files to this input pattern.
    ///
    /// # Errors
    ///
    /// Returns an error if the output path cannot be resolved or inspected.
    pub(super) fn reads(&self, checkout: &Path, out: &Path) -> Result<bool> {
        if self.matcher.is_none() {
            return Ok(paths::overlaps(&self.name, out));
        }

        if self.name.starts_with(out) || self.matches(out) {
            return Ok(true);
        }

        if metadata(&checked(checkout, out)?)?.is_some_and(|entry| !entry.is_dir()) {
            return Ok(false);
        }

        for prefix in self.name.ancestors().skip(1).filter(|p| !p.is_empty()) {
            if compile_glob(prefix)
                .is_ok_and(|g| g.is_match_glob_path(out.as_os_str().as_encoded_bytes()))
            {
                return Ok(true);
            }
        }

        let pattern = self.name.to_string_lossy();
        let spans_directories = pattern.match_indices(['{', '(']).any(|(start, _)| {
            pattern[start..]
                .split(['}', ')'])
                .next()
                .is_some_and(|alternatives| alternatives.contains('/'))
        });
        Ok(spans_directories && paths::overlaps(&self.base, out))
    }
}

fn compile_glob(path: &Path) -> Result<PatternSet> {
    let alternatives = brace_expansion::expand(&path.to_string_lossy());
    let options = PatternOptions::walker().braces(false);
    Ok(PatternSet::new(alternatives, options)?)
}
