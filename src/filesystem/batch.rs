use std::sync::LazyLock;

use anyhow::{Result, anyhow};
use rayon::iter::{IndexedParallelIterator, IntoParallelRefIterator, ParallelIterator};
use rayon::{ThreadPool, ThreadPoolBuildError, ThreadPoolBuilder};

/// The minimum number of items per task for the default filesystem batch.
pub(crate) const DEFAULT_MIN_BATCH_SIZE: usize = 256;

/// The number of workers shared by filesystem batches.
pub(crate) const WORKER_COUNT: usize = 4;

/// Runs filesystem work on Warm's shared pool and waits for its result.
///
/// # Errors
///
/// Returns an error if the pool cannot start or the operation fails.
pub(super) fn run<T: Send>(work: impl FnOnce() -> Result<T> + Send) -> Result<T> {
    static WORKERS: LazyLock<Result<ThreadPool, ThreadPoolBuildError>> =
        LazyLock::new(|| ThreadPoolBuilder::new().num_threads(WORKER_COUNT).build());
    let workers = WORKERS
        .as_ref()
        .map_err(|e| anyhow!("Starting filesystem workers: {e}"))?;
    workers.install(work)
}

/// Runs two filesystem operations and returns both results in argument order.
///
/// # Errors
///
/// Returns an error if workers cannot start or an operation fails. When both
/// operations fail, the first operation's error takes precedence.
pub(crate) fn try_join<A: Send, B: Send>(
    first: impl FnOnce() -> Result<A> + Send,
    second: impl FnOnce() -> Result<B> + Send,
) -> Result<(A, B)> {
    run(|| {
        let (first, second) = rayon::join(first, second);
        Ok((first?, second?))
    })
}

/// Applies an operation to each item and returns the results in input order.
///
/// # Errors
///
/// Returns an error if workers cannot start or an operation fails.
pub(crate) fn map<T: Sync, U: Send>(
    items: &[T],
    operation: impl Fn(&T) -> Result<U> + Sync,
) -> Result<Vec<U>> {
    map_with_min_batch_size(items, DEFAULT_MIN_BATCH_SIZE, operation)
}

/// Applies an operation to each item and returns the results in input order.
///
/// Uses parallel workers when at least two batches fit.
///
/// # Errors
///
/// Returns an error if workers cannot start or an operation fails. Other
/// operations may finish after a failure when they run in parallel.
pub(crate) fn map_with_min_batch_size<T: Sync, U: Send>(
    items: &[T],
    min_batch_size: usize,
    operation: impl Fn(&T) -> Result<U> + Sync,
) -> Result<Vec<U>> {
    if items.len() / 2 < min_batch_size {
        return items.iter().map(&operation).collect();
    }
    run(|| {
        items
            .par_iter()
            .with_min_len(min_batch_size)
            .map(&operation)
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_MIN_BATCH_SIZE, map};

    #[test]
    fn a_batch_that_cannot_split_stays_on_the_calling_thread() {
        let caller = std::thread::current().id();
        let items = [(); 2 * DEFAULT_MIN_BATCH_SIZE - 1];
        let threads = map(&items, |()| Ok(std::thread::current().id())).unwrap();
        assert_eq!(threads, [caller; 2 * DEFAULT_MIN_BATCH_SIZE - 1]);
    }
}
