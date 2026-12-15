//! `pf work`: build torrents for queued model requests, streaming the files from Hugging Face through
//! memory (no model bytes on disk), and submit them under the user's account.
//!
//! Modules: runner (the loop), jobs (one job), site (the work endpoints), renewal (the lease
//! heartbeat), build and hasher (stream and hash one job), source (Hugging Face reads), state,
//! checkpoint and blocks (the lane's private files), resumable (SHA-256 that survives a restart).

mod blocks;
mod build;
mod checkpoint;
pub mod errors;
mod hasher;
pub mod job;
mod jobs;
pub mod renewal;
pub mod resumable;
mod runner;
pub mod site;
pub mod source;
pub mod state;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

pub use build::{BuildArgs, Built, build};
pub use checkpoint::{DoneFile, Partial, Progress, load_progress};
pub use errors::WorkError;
pub use job::Job;
pub use runner::{LEASE_HELD_PAUSE, WORK_BACKOFF_MAX, WORK_BACKOFF_MIN};
pub use state::{Lane, validate_name};

use crate::account;
use crate::api::SiteClient;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::hf::HfClient;
use crate::prompt::Ask;

pub use blocks::BlockSidecar;

/// Progress of a streamed job, shown by the CLI on a terminal. Every method has a no-op default.
pub trait WorkProgress: Send + Sync {
    fn start(&self, _total: u64) {}
    fn advance(&self, _bytes: u64) {}
    /// Bytes an earlier run already hashed: progress, but not downloaded.
    fn reuse(&self, _bytes: u64) {}
    fn finish(&self) {}
}

pub struct NoProgress;

impl WorkProgress for NoProgress {}

/// Every pause of the loop goes through this (seconds); an error ends the run with it. Tests record
/// pauses here instead of waiting.
pub type Sleeper =
    Arc<dyn Fn(u64) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> + Send + Sync>;

/// The flags of `pf work`, as numbers the library uses.
#[derive(Debug, Clone)]
pub struct WorkOptions {
    pub once: bool,
    /// Files streamed and hashed at once within one lease (1 = piece checkpoints).
    pub hashing_threads: usize,
    pub clear_progress: bool,
    pub name: Option<String>,
    /// Seconds between checks when nothing is queued.
    pub idle: u64,
    /// GiB; Some(0) means any size, None the server's default cap.
    pub max_size_gib: Option<u64>,
    /// Decimal MB/s for every Hugging Face stream of a job together.
    pub max_download_rate: Option<f64>,
    /// HTTP connections per file, 1 to 8.
    pub connections: usize,
    /// Where the lane's files live; None: next to the key file (shared with the Python client).
    pub state_dir: Option<PathBuf>,
}

impl Default for WorkOptions {
    fn default() -> Self {
        WorkOptions {
            once: false,
            hashing_threads: 1,
            clear_progress: false,
            name: None,
            idle: 300,
            max_size_gib: None,
            max_download_rate: None,
            connections: source::CONNECTIONS,
            state_dir: None,
        }
    }
}

/// What the caller can hold for a run: the pauses and the progress display.
pub struct Hooks {
    pub sleep: Option<Sleeper>,
    pub progress: Arc<dyn WorkProgress>,
}

impl Default for Hooks {
    fn default() -> Self {
        Hooks {
            sleep: None,
            progress: Arc::new(NoProgress),
        }
    }
}

/// Everything a job needs that does not change between jobs.
pub struct Ctx {
    pub site: Arc<SiteClient>,
    pub hf: Arc<HfClient>,
    pub key: String,
    pub trackers: Vec<String>,
    pub lane: Lane,
    pub api: String,
    pub progress: Arc<dyn WorkProgress>,
}

/// The per-run numbers jobs read.
#[derive(Debug, Clone)]
pub struct Opts {
    pub once: bool,
    pub idle: u64,
    pub max_bytes: Option<u64>,
    /// Bytes per second.
    pub rate: Option<f64>,
    pub connections: usize,
    pub threads: usize,
}

fn consent(api: &str, ask: &dyn Ask) -> Result<()> {
    println!(
        "
==> pf work: you build the torrent for one queued model at a time. Its files are streamed from
    Hugging Face through memory; no model bytes are written to disk. Their hashes and progress are saved
    in a private checkpoint so an interrupted run can resume. Parallel jobs and jobs without resumable
    hashing save progress at file boundaries. Checkpoints have no size limit.
    Block proofs may also use a temporary file. The torrent is listed on Pirate Face under your
    account. Verified work earns points: see {api}/how-it-works.
    Terms: {api}/terms#model-torrent-submissions"
    );
    if !ask.yes() && ask.line("    Type yes to start: ", false)? != "yes" {
        return Err(Error::Refused("not started".into()));
    }
    Ok(())
}

fn default_sleep() -> Sleeper {
    Arc::new(|s| {
        Box::pin(async move {
            tokio::time::sleep(std::time::Duration::from_secs(s)).await;
            Ok(())
        })
    })
}

/// Run `pf work`: the key, the consent prompt, then the loop until --once is done or the run is
/// stopped. Returns the exit code; an error is a message for "error: ..." and exit 1.
pub async fn run(config: &Config, ask: &dyn Ask, opts: WorkOptions, hooks: Hooks) -> Result<u8> {
    let key = account::load_key(config, ask)?;
    consent(&config.api, ask)?;
    run_consented(config, key, opts, hooks).await
}

/// `run` after the key is known and the user has agreed (library callers that already asked).
pub async fn run_consented(
    config: &Config,
    key: String,
    opts: WorkOptions,
    hooks: Hooks,
) -> Result<u8> {
    if let Some(name) = opts.name.as_deref() {
        validate_name(name).map_err(|e| Error::Invalid(format!("--name: {e}")))?;
    }
    let lane = match opts.state_dir {
        Some(dir) => Lane {
            dir,
            name: opts.name.clone(),
        },
        None => Lane::beside_key(opts.name.clone()),
    };
    let max_bytes = match opts.max_size_gib {
        Some(g) => Some(
            g.checked_mul(1 << 30)
                .ok_or_else(|| Error::Invalid("--max-size is too large".into()))?,
        ),
        None => None,
    };
    // Library callers skip the CLI's parser: a rate of 0, a negative or a non-finite one would make
    // the limiter's pause infinite (and Duration panics on that).
    let rate = match opts.max_download_rate {
        Some(r) if r > 0.0 && (r * 1_000_000.0).is_finite() => Some(r * 1_000_000.0),
        Some(_) => {
            return Err(Error::Invalid(
                "--max-download-rate must be a positive number of MB/s".into(),
            ));
        }
        None => None,
    };
    // The lock comes first: clearing progress while another worker holds this lane would delete the
    // checkpoint it is writing.
    let _lock = match state::lock(&lane) {
        Ok(l) => l,
        Err(state::LockError::Held) => {
            return Err(Error::Refused(format!(
                "worker {} already has an active checkpoint lock; stop it or choose another --name",
                lane.label()
            )));
        }
        Err(state::LockError::Io(e)) => return Err(Error::Refused(e)),
    };
    if opts.clear_progress {
        state::clear_files(&lane)
            .map_err(|e| Error::Refused(format!("could not remove progress checkpoint: {e}")))?;
        println!(
            "Discarded saved progress hashes for this worker; the saved lease was not changed."
        );
    }
    let site = Arc::new(SiteClient::new(config)?);
    let trackers = site.trackers(Some(&key)).await;
    let ctx = Ctx {
        hf: Arc::new(HfClient::new(config)?),
        site,
        key,
        trackers,
        lane,
        api: config.api.clone(),
        progress: hooks.progress,
    };
    let run_opts = Opts {
        once: opts.once,
        idle: opts.idle,
        max_bytes,
        rate,
        connections: opts.connections.clamp(1, source::MAX_CONNECTIONS),
        threads: opts.hashing_threads.max(1),
    };
    let sleep = hooks.sleep.unwrap_or_else(default_sleep);
    runner::run_locked(&ctx, &run_opts, &sleep).await
}
