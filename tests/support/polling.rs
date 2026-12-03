use std::thread;
use std::time::{Duration, Instant};

#[track_caller]
pub(crate) fn wait_for(
    event: &str,
    timeout: Duration,
    interval: Duration,
    mut ready: impl FnMut() -> bool,
) {
    let deadline = Instant::now() + timeout;
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {event}");
        thread::sleep(interval);
    }
}
