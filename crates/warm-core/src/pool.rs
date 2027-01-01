mod checkout;
mod checkout_id;
pub mod edit;
pub mod inspect;
mod job;
mod last_build;
mod lease;
mod machine;
pub mod prune;
mod queue;
mod safety;
mod selection;
mod state;

pub(crate) use checkout_id::BuildCheckoutId;
pub(crate) use last_build::LastSuccessfulBuild;
pub(crate) use lease::Lease;

pub(crate) use prune::Removal;
pub(crate) use selection::reserve;
pub(crate) use state::lock;

use crate::{config::Config, repo::Repo};
use anyhow::Result;
use std::{fs::File, path::PathBuf};

/// Holds the repository lock while a command inspects or changes the pool.
///
/// Changes require exclusive access even when callers share the same lock.
///
/// ```compile_fail,E0308
/// use warm_core::pool::{LockedPool, edit};
///
/// fn release(pool: &LockedPool) {
///     let _ = edit::release(pool, None);
/// }
/// ```
#[derive(Debug)]
pub struct LockedPool {
    pub(crate) repo: Repo,
    _guard: File,
}

impl LockedPool {
    /// Locks the pool and recovers any interrupted output delivery.
    ///
    /// # Errors
    ///
    /// Returns an error if Warm cannot lock the pool or recover the outputs.
    pub fn open(repo: Repo) -> Result<Self> {
        let guard = lock(&repo)?;
        crate::mirror::recover(&repo)?;
        Ok(Self {
            repo,
            _guard: guard,
        })
    }

    /// Publishes the configured cache paths when no builds are active.
    ///
    /// # Errors
    ///
    /// Returns an error if the pool is busy or Warm cannot save the caches.
    pub fn save_caches(&mut self) -> Result<()> {
        lease::ensure_can_save_caches(&self.repo)?;
        Config::load(&self.repo)?.save_caches(&self.repo)
    }

    /// Returns the shared cache directory for this repository.
    pub fn cache_directory(&self) -> PathBuf {
        self.repo.state.join("cache")
    }
}
