use super::job::{Job, job_group_is_running, process_group_is_running, read_job};
use super::state::ids;
use crate::filesystem::{create_private_dir, file_lock};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    env,
    fs::{self, File},
    io,
    path::PathBuf,
};

/// The minimum free space to leave on the pool volume, configured in gibibytes.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(try_from = "f64")]
pub struct FreeSpaceTarget(f64);

/// Build limits shared by the repositories that use this Warm home directory.
#[derive(Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Settings {
    pub(super) max_concurrent: u32,
    #[serde(rename = "minFreeGiB")]
    pub(super) free_space_target: FreeSpaceTarget,
}

/// The Warm home directory and the settings shared by builds that use it.
pub(super) struct Machine {
    home: PathBuf,
}

impl TryFrom<f64> for FreeSpaceTarget {
    type Error = anyhow::Error;

    fn try_from(gib: f64) -> Result<Self> {
        ensure!(
            (0.0..=8_388_607.999_999_999).contains(&gib),
            "Invalid free-space target"
        );
        Ok(Self(gib))
    }
}

impl FreeSpaceTarget {
    /// Returns the configured free-space target in gibibytes.
    pub(super) fn gib(self) -> f64 {
        self.0
    }

    /// Returns the target in bytes, rounding fractional bytes up.
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "The validated GiB limit gives an integer byte count below 2^53."
    )]
    pub(super) fn bytes(self) -> u64 {
        (self.0 * 1_073_741_824.0).ceil() as u64
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_concurrent: 3,
            free_space_target: FreeSpaceTarget::default(),
        }
    }
}

impl Machine {
    /// Opens the Warm home directory, creating it on first use.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid or inaccessible home directory.
    pub(super) fn open() -> Result<Self> {
        let home = match env::var_os("WARM_HOME") {
            Some(path) => PathBuf::from(path),
            None => default_home()?,
        };
        ensure!(home.is_absolute(), "WARM_HOME must be an absolute path");
        create_private_dir(&home)?;

        Ok(Self { home })
    }

    /// Reads the current build limits, using defaults when there is no settings file.
    ///
    /// # Errors
    ///
    /// Returns an error if the settings file is invalid or unreadable.
    pub(super) fn settings(&self) -> Result<Settings> {
        let path = self.home.join("settings.json5");
        let settings: Settings = match fs::read_to_string(&path) {
            Ok(data) => json5::from_str(&data).with_context(|| path.display().to_string())?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(e.into()),
        };
        ensure!(
            (1..=128).contains(&settings.max_concurrent),
            "Invalid build limits at {}",
            path.display()
        );

        Ok(settings)
    }

    /// Registers a build while holding the machine admission lock so concurrent repositories
    /// see its permit before they count the remaining capacity.
    ///
    /// # Errors
    ///
    /// Returns an error if the settings or active permits cannot be read or registration fails.
    pub(super) fn try_admit<T>(
        &self,
        register: impl FnOnce(File, PathBuf) -> Result<T>,
    ) -> Result<Option<T>> {
        let Some(_admission) = file_lock::try_acquire(&self.home.join("admission.lock"))? else {
            return Ok(None);
        };
        let limit = self.settings()?.max_concurrent;
        if self.jobs()?.len() >= usize::try_from(limit)? {
            return Ok(None);
        }

        for id in 1..=limit {
            let path = self.home.join(format!("permit-{id}.job"));
            if let Some(permit) = file_lock::try_acquire(&path.with_extension("lock"))?
                && !job_group_is_running(&path)?
            {
                return register(permit, path).map(Some);
            }
        }

        Ok(None)
    }

    /// Lists builds holding a machine permit, including jobs with a surviving process group.
    ///
    /// # Errors
    ///
    /// Returns an error if a job record, lock or process group cannot be checked.
    pub(super) fn jobs(&self) -> Result<Vec<Job>> {
        let mut jobs = vec![];
        for id in ids(&self.home, "permit-", ".job")? {
            let status = self.home.join(format!("{id}.job"));
            if let Some(job) = read_job(&status)?
                && (file_lock::try_acquire(&status.with_extension("lock"))?.is_none()
                    || process_group_is_running(job.group)?)
            {
                jobs.push(job);
            }
        }

        Ok(jobs)
    }
}

fn default_home() -> Result<PathBuf> {
    #[cfg(target_os = "linux")]
    if let Some(state) = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return Ok(state.join("warm"));
    }

    #[cfg(target_os = "macos")]
    let directory = "Library/Application Support/warm";
    #[cfg(target_os = "linux")]
    let directory = ".local/state/warm";
    let home = env::var_os("HOME").context("Missing home directory")?;
    Ok(PathBuf::from(home).join(directory))
}

#[cfg(test)]
mod tests {
    use super::{Job, Machine};
    use crate::filesystem::write_json;
    use std::fs;

    #[test]
    fn admission_rechecks_the_limit_and_counts_permits_above_it() {
        let home = tempfile::tempdir().unwrap();
        let machine = Machine {
            home: home.path().to_owned(),
        };
        let set_limit = |limit: u32| {
            let settings = home.path().join("settings.json5");
            fs::write(settings, format!("{{maxConcurrent: {limit}}}")).unwrap();
        };
        let job = Job {
            pid: std::process::id(),
            source: home.path().to_owned(),
            command: vec!["build".into()],
            group: None,
        };
        let admit = || {
            machine
                .try_admit(|permit, path| {
                    write_json(&path, &job)?;
                    Ok(permit)
                })
                .unwrap()
        };

        set_limit(3);
        let first = admit().expect("first build");
        let second = admit().expect("second build");
        let third = admit().expect("third build");
        assert!(admit().is_none(), "all three permits are in use");

        set_limit(1);
        drop(first);
        assert!(admit().is_none(), "two builds exceed the new limit");
        drop(second);
        assert!(admit().is_none(), "one build fills the new limit");

        set_limit(2);
        assert!(admit().is_some(), "the higher limit allows another build");

        set_limit(1);
        drop(third);
        assert!(admit().is_some(), "the last build released its permit");
    }
}
