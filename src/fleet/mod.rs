//! `pf smart-seed`: pledge a disk budget; the node rotates the most-needed individual model files inside
//! a dedicated Smart Seeding directory and seeds them from there (port of the Python `fleet` package).
//!
//! Modules: `runner` (the loop and the entry point), `plan` (the API's answer), `apply` (what a plan asks
//! the directory to do), `store` (the directory's manifest), `engine` and `wait` (the files themselves,
//! through librqbit), `heartbeat` (the liveness beat to the site).

pub mod apply;
mod engine;
pub mod heartbeat;
mod live;
pub mod plan;
pub mod runner;
pub mod store;
mod wait;

use std::sync::Arc;

pub use apply::{Decision, FetchJob, decide};
pub use engine::{Engine, FetchError, Fetched, LiveEngine};
pub use heartbeat::Live;
pub use plan::{Plan, PlanFile, PlanModel};
pub use runner::{Backoff, Options, apply_once, fleet_dir, run};
pub use store::{HeldFile, Store};

/// One line of output. The library never prints; the CLI writes `Out` to stdout and `Err` to stderr,
/// as the Python client does, and renders `Event` as download progress.
#[derive(Debug, Clone)]
pub enum Msg {
    Out(String),
    Err(String),
    Event(crate::download::Event),
}

pub type Sink = Arc<dyn Fn(Msg) + Send + Sync>;

/// The prefix every Smart Seeding note carries in the Python client.
pub(crate) const TAG: &str = "[pirateface] smart-seed:";

/// A byte count as decimal GB with two decimals (Python's `ui.gb`).
pub fn gb(n: i64) -> String {
    format!("{:.2} GB", n as f64 / 1e9)
}
