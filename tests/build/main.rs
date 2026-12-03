mod diagnostics;
mod environment;
mod history;
mod in_place;
#[path = "../support/polling.rs"]
mod polling;
mod recovery;
mod reports;
#[path = "../support/mod.rs"]
mod support;
mod terminal;

use serde_json::Value;
use support::Sample;

fn latest(sample: &Sample) -> Value {
    serde_json::from_str(&sample.warm(&["explain", "--json"])).unwrap()
}
