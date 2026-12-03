use anyhow::{Result, ensure};

/// Returns the arithmetic mean in the same unit as the timing samples.
///
/// # Errors
///
/// Returns an error for an empty sample or a count too large to represent as a 32-bit unsigned
/// integer.
pub(crate) fn mean_time(samples: impl ExactSizeIterator<Item = f64>) -> Result<f64> {
    let count = u32::try_from(samples.len())?;
    ensure!(count > 0, "Missing timing samples");
    Ok(samples.sum::<f64>() / f64::from(count))
}

/// Returns the median byte count, or `None` for an empty sample.
pub(crate) fn median_bytes(mut samples: Vec<i128>) -> Option<i128> {
    let last = samples.len().checked_sub(1)?;
    samples.sort_unstable();
    Some(i128::midpoint(
        samples[last / 2],
        samples[samples.len() / 2],
    ))
}
