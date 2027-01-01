//! Per-thread observations for the command integration test.
use std::cell::Cell;
thread_local! {
    pub(super) static CONFIG_READS: Cell<u32> = const { Cell::new(0) };
    pub(super) static INSPECTIONS: Cell<u32> = const { Cell::new(0) };
    pub(super) static NATIVE_CHECKSUMS: Cell<u32> = const { Cell::new(0) };
}

/// Returns the inspection, configuration read and checksum counts and resets them.
pub fn take() -> (u32, u32, u32) {
    (
        INSPECTIONS.replace(0),
        CONFIG_READS.replace(0),
        NATIVE_CHECKSUMS.replace(0),
    )
}
