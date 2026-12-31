use std::sync::LazyLock;

use anyhow::{Result, anyhow};
use rayon::iter::{
    IndexedParallelIterator, IntoParallelIterator, IntoParallelRefIterator, ParallelIterator,
};
use rayon::{ThreadPool, ThreadPoolBuildError, ThreadPoolBuilder};

/// The minimum number of items per task for the default filesystem batch.
pub(crate) const DEFAULT_MIN_BATCH_SIZE: usize = 256;

/// The number of workers shared by filesystem batches.
pub(crate) const WORKER_COUNT: usize = 4;

const MAX_DIRECTORY_READERS: usize = 8;
pub(crate) const MIN_ENTRIES_PER_TASK: usize = 64;
pub(crate) const DIRECTORY_CHUNK_SIZE: usize = 1024;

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

pub(crate) fn map_directory<T: Sync, U: Send>(
    items: &[T],
    min_batch_size: usize,
    read: impl Fn(&T) -> Result<U> + Sync,
) -> Result<Vec<U>> {
    if items.len() / 2 < min_batch_size {
        return items.iter().map(read).collect();
    }
    with_directory_readers(|| {
        items
            .par_iter()
            .with_min_len(min_batch_size)
            .map(&read)
            .collect()
    })
}

pub(super) fn all_entries<T: Send>(
    entries: Vec<T>,
    check: impl Fn(T) -> Result<bool> + Sync,
) -> Result<bool> {
    // A later read error must not override an earlier mismatch.
    let stop = |result: &Result<bool>| !matches!(result, Ok(true));
    if entries.len() < 2 * MIN_ENTRIES_PER_TASK {
        return entries
            .into_iter()
            .map(check)
            .find(stop)
            .unwrap_or(Ok(true));
    }
    with_directory_readers(|| {
        entries
            .into_par_iter()
            .with_min_len(MIN_ENTRIES_PER_TASK)
            .map(&check)
            .find_first(stop)
            .unwrap_or(Ok(true))
    })
}

fn with_directory_readers<T: Send>(work: impl FnOnce() -> Result<T> + Send) -> Result<T> {
    static READERS: LazyLock<Option<ThreadPool>> = LazyLock::new(|| {
        let available = std::thread::available_parallelism().ok()?.get();
        if available <= WORKER_COUNT {
            return None;
        }
        ThreadPoolBuilder::new()
            .num_threads(available.min(MAX_DIRECTORY_READERS))
            .build()
            .ok()
    });
    match READERS.as_ref() {
        Some(readers) => readers.install(work),
        None => run(work),
    }
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_MIN_BATCH_SIZE, MAX_DIRECTORY_READERS, all_entries, map, map_directory};
    use std::collections::HashSet;

    #[test]
    fn nested_directories_share_the_reader_limit() {
        let threads = map_directory(&[(); 1024], 64, |()| {
            let mut children = map_directory(&[(); 180], 64, |()| Ok(std::thread::current().id()))?;
            children.push(std::thread::current().id());
            Ok(children)
        })
        .unwrap();
        let readers: HashSet<_> = threads.into_iter().flatten().collect();
        assert!(readers.len() <= MAX_DIRECTORY_READERS, "{readers:?}");
    }

    #[test]
    fn the_first_mismatch_or_read_error_decides_a_directory_comparison() {
        for count in [3, 1000] {
            let mut entries = vec![Some(true); count];
            let read = |entry: Option<bool>| entry.ok_or_else(|| anyhow::anyhow!("unreadable"));
            entries[1] = Some(false);
            entries[count - 1] = None;
            assert!(!all_entries(entries.clone(), read).unwrap());
            entries.swap(1, count - 1);
            assert_eq!(
                all_entries(entries, read).unwrap_err().to_string(),
                "unreadable"
            );
        }
    }

    #[test]
    fn a_batch_that_cannot_split_stays_on_the_calling_thread() {
        let caller = std::thread::current().id();
        let items = [(); 2 * DEFAULT_MIN_BATCH_SIZE - 1];
        let threads = map(&items, |()| Ok(std::thread::current().id())).unwrap();
        assert_eq!(threads, [caller; 2 * DEFAULT_MIN_BATCH_SIZE - 1]);
    }
}
