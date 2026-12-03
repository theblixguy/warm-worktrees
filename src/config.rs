mod arguments;
mod cache_snapshots;
mod environment;
mod paths;
mod preference;
mod prepare;
mod profile;
mod typescript;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::repo::{Repo, source_files::SourceFiles};
use arguments::executable_names;
pub(crate) use cache_snapshots::{
    SnapshotRetirement, discard_failed_snapshots, prune_cache_snapshots,
};
use paths::{checked, normalize, overlaps, stable_unique};
pub(crate) use prepare::preparation_state_path;
pub(crate) use profile::Remarks;
use profile::{Compiler, Profile, applicable};
pub(crate) use typescript::CompilerInvocation;

/// Stores repository settings and serialises the subset that governs checkout reuse.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Config {
    #[serde(skip_serializing)]
    pub(crate) verification_files: Vec<PathBuf>,
    builtin_profiles: bool,
    profiles: Vec<Profile>,
    #[serde(skip_serializing)]
    pub(crate) pool_size: Option<u32>,
    pub(crate) retain: Vec<PathBuf>,
    /// Cache paths Warm can copy into another checkout when the destination is missing.
    pub(crate) copy_to_new_checkouts: Vec<PathBuf>,
    prepare: Vec<prepare::Step>,
    pub(crate) reset_on_revision_change: Vec<PathBuf>,
    pub(crate) include_ignored: Vec<PathBuf>,
    #[serde(skip_serializing)]
    pub(crate) outputs: Vec<PathBuf>,
    env: BTreeMap<String, String>,
}

/// Holds one build’s command, preparation steps and cache policy as Warm learns which paths it can reuse.
#[derive(Debug)]
pub(crate) struct Plan<'config> {
    pub(crate) command: Vec<String>,
    pub(crate) retain: Vec<PathBuf>,
    config: &'config Config,
    pub(crate) reset_on_change: Vec<PathBuf>,
    pub(crate) inferred_retain: Vec<PathBuf>,
    pub(crate) typescript: Option<CompilerInvocation>,
    typecheck_cache: cache_snapshots::CacheGroup,
    pub(crate) profile: Option<String>,
    pub(crate) remarks: Option<Remarks>,
    pub(crate) env: BTreeMap<String, String>,
    steps: Vec<prepare::StepSelection<'config>>,
    explicit: cache_snapshots::CacheGroup,
    inferred: cache_snapshots::CacheGroup,
    compiler: Option<Compiler>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            builtin_profiles: true,
            verification_files: Vec::new(),
            profiles: Vec::new(),
            pool_size: None,
            retain: Vec::new(),
            copy_to_new_checkouts: Vec::new(),
            prepare: Vec::new(),
            reset_on_revision_change: Vec::new(),
            include_ignored: Vec::new(),
            outputs: Vec::new(),
            env: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Loads project settings from the source worktree, using the defaults when the file is
    /// absent.
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration cannot be read or validated.
    pub(crate) fn load(repo: &Repo) -> Result<Self> {
        Self::load_path(&repo.source)
    }

    /// Loads and validates the settings in a checkout's `warm.json5` file.
    ///
    /// # Errors
    ///
    /// A missing file selects the defaults. Other read errors and invalid settings are reported to
    /// the caller.
    pub(crate) fn load_path(root: &Path) -> Result<Self> {
        let path = root.join("warm.json5");
        Self::from_contents(root, fs::read_to_string(&path))
            .with_context(|| path.display().to_string())
    }

    /// Reads the copied settings, resolving a configuration symlink from the source worktree.
    ///
    /// # Errors
    ///
    /// Returns an error if the selected configuration cannot be read or validated.
    pub(crate) fn load_mirrored(repo: &Repo, checkout: &Path) -> Result<Self> {
        let path = checkout.join("warm.json5");
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path);
        match file {
            Err(error) if error.raw_os_error() == Some(libc::ELOOP) => Self::load(repo),
            result => Self::from_contents(checkout, result.and_then(io::read_to_string))
                .with_context(|| path.display().to_string()),
        }
    }

    fn from_contents(root: &Path, contents: io::Result<String>) -> Result<Self> {
        let mut config = match contents {
            Ok(text) => json5::from_str(&text)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(error) => return Err(error.into()),
        };
        config.validate(root)?;
        if config.builtin_profiles {
            let bundled = bundled_profiles()?;
            for profile in bundled {
                if !config
                    .profiles
                    .iter()
                    .any(|p| p.executable == profile.executable)
                {
                    config.profiles.push(profile.clone());
                }
            }
        }

        Ok(config)
    }

    fn validate(&mut self, root: &Path) -> Result<()> {
        ensure!(
            self.pool_size.is_none_or(|v| (1..=128).contains(&v)),
            "poolSize must be an integer from 1 to 128"
        );

        for paths in [
            &mut self.verification_files,
            &mut self.retain,
            &mut self.copy_to_new_checkouts,
            &mut self.reset_on_revision_change,
            &mut self.include_ignored,
            &mut self.outputs,
        ] {
            for path in paths {
                *path = normalize(path)?;
            }
        }

        stable_unique(&mut self.copy_to_new_checkouts);
        validate_profiles(&mut self.profiles)?;

        self.retain
            .extend(self.copy_to_new_checkouts.iter().cloned());
        for step in &mut self.prepare {
            step.validate()?;
            self.retain.extend(step.outputs.iter().cloned());
        }

        stable_unique(&mut self.retain);
        let roles: Vec<_> = self
            .include_ignored
            .iter()
            .chain(&self.retain)
            .chain(&self.reset_on_revision_change)
            .collect();

        for (i, path) in roles.iter().enumerate() {
            checked(root, path)?;
            ensure!(
                !roles[i + 1..].iter().any(|other| overlaps(path, other)),
                "Overlapping input or retention paths at {}",
                path.display()
            );
        }

        self.validate_outputs()
    }

    /// Selects preparation steps from the requested command before applying profile defaults.
    ///
    /// # Errors
    ///
    /// Returns an error for an empty command or if Warm cannot resolve the build environment or
    /// profile paths.
    pub(crate) fn plan(
        &self,
        repo: &Repo,
        command: &[String],
        source: &mut SourceFiles<'_>,
    ) -> Result<Plan<'_>> {
        ensure!(!command.is_empty(), "Put -- before the build command.");

        let names = executable_names(&repo.source, &repo.cwd, &command[0]);
        let profile = applicable(&self.profiles, &names);

        let mut plan = Plan {
            command: command.to_vec(),
            steps: self
                .prepare
                .iter()
                .map(|step| step.select(&names, command))
                .collect(),
            config: self,
            retain: self.retain.clone(),
            reset_on_change: self.reset_paths().cloned().collect(),
            inferred_retain: Vec::new(),
            typescript: None,
            typecheck_cache: cache_snapshots::CacheGroup::default(),
            profile: profile.map(|p| p.executable.clone()),
            remarks: profile.and_then(|p| p.remarks.clone()),
            explicit: cache_snapshots::CacheGroup::explicit(&self.copy_to_new_checkouts),
            inferred: cache_snapshots::CacheGroup::default(),
            compiler: None,
            env: self.environment(repo)?,
        };

        if let Some(profile) = profile.filter(|p| p.matches(command)) {
            profile.apply(repo, &mut plan, source)?;
        }

        plan.inferred_retain = plan
            .retain
            .iter()
            .filter(|p| !self.retain.contains(p))
            .cloned()
            .collect();

        Ok(plan)
    }

    /// Returns the canonical settings recorded after a successful build.
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration cannot be encoded as JSON.
    pub(crate) fn reuse_policy(&self) -> Result<String> {
        Ok(serde_json::to_value(self)?.to_string())
    }

    fn reset_paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.reset_on_revision_change.iter().chain(&self.outputs)
    }

    /// Lists the outputs declared by preparation steps, including steps for other commands.
    pub(crate) fn prepared_outputs(&self) -> impl Iterator<Item = &PathBuf> {
        self.prepare.iter().flat_map(|step| &step.outputs)
    }

    /// Adds command-line outputs and checks them against the project's configured paths.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid paths or conflicting output settings.
    pub(crate) fn add_requested_outputs(&mut self, extra: &[PathBuf]) -> Result<()> {
        if extra.is_empty() {
            return Ok(());
        }
        for output in extra {
            self.outputs.push(normalize(output)?);
        }

        self.validate_outputs()
    }

    fn validate_outputs(&mut self) -> Result<()> {
        self.outputs = paths::outermost(&self.outputs);
        for (i, p) in self.outputs.iter().enumerate() {
            ensure!(
                !self.outputs[i + 1..]
                    .iter()
                    .chain(&self.include_ignored)
                    .any(|o| overlaps(p, o)),
                "Overlapping output paths at {}",
                p.display()
            );
        }

        Ok(())
    }
}

fn bundled_profiles() -> Result<&'static [Profile]> {
    static PROFILES: std::sync::LazyLock<Result<Vec<Profile>>> = std::sync::LazyLock::new(|| {
        let mut profiles: Vec<Profile> = json5::from_str(include_str!("../profiles.json5"))?;
        validate_profiles(&mut profiles)?;
        Ok(profiles)
    });

    PROFILES
        .as_deref()
        .map_err(|error| anyhow::anyhow!("Invalid built-in profiles: {error:#}"))
}

fn validate_profiles(profiles: &mut [Profile]) -> Result<()> {
    let mut names = BTreeSet::new();
    for profile in profiles {
        profile.validate()?;
        ensure!(
            names.insert(&profile.executable),
            "Each executable can occur only once per profile list"
        );
    }
    Ok(())
}

fn hash_json(value: &impl Serialize) -> Result<String> {
    let mut hash = digest_io::IoWrapper(Sha256::new());
    serde_json::to_writer(&mut hash, value)?;
    Ok(hex::encode(hash.0.finalize()))
}
