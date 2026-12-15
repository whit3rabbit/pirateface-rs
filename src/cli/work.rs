//! `pf work`: build torrents for queued model requests, streamed from Hugging Face.

use std::process::ExitCode;
use std::sync::Arc;

use pirateface::Config;
use pirateface::work::{self, Hooks, WorkOptions};

use super::ask::for_flags;
use super::render::ByteBar;

/// Server-side cap mirrored from the Python client: HTTP connections per file.
const MAX_CONNECTIONS: u8 = 8;

#[derive(clap::Args)]
pub struct Args {
    /// Take one job and exit.
    #[arg(long)]
    pub once: bool,
    /// Stream and hash up to N files concurrently within one lease (1 to 256, default 1). Parallel
    /// jobs checkpoint at file boundaries and share --max-download-rate and the --connections
    /// lookahead. Peak memory is about (2 x N + connections) x 32 MiB.
    #[arg(long, value_name = "N", default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..=256))]
    pub hashing_threads: u16,
    /// Discard this worker's saved piece and file hashes; the lease is kept.
    #[arg(long)]
    pub clear_progress: bool,
    /// Optional label shown next to your account name on the rescue board (1 to 24 letters, digits, . _ -).
    #[arg(long, value_parser = work_name)]
    pub name: Option<String>,
    /// Seconds between checks when nothing is queued.
    #[arg(long, default_value_t = 300)]
    pub idle: u64,
    /// Biggest model to take, in GiB; 0 means any size (default: the server's 500 GiB cap).
    #[arg(long, value_name = "GiB")]
    pub max_size: Option<u64>,
    /// Per-process Hugging Face download rate in decimal MB/s (default: unlimited).
    #[arg(long, value_name = "MB/s", value_parser = download_rate)]
    pub max_download_rate: Option<f64>,
    /// HTTP connections that fetch a file from Hugging Face at once, 1 to 8. With more than one
    /// hashing thread, every file gets one and the rest are shared.
    #[arg(long, value_name = "N", default_value_t = 4, value_parser = clap::value_parser!(u8).range(1..=MAX_CONNECTIONS as i64))]
    pub connections: u8,
    /// Skip the prompt; only on the user's explicit OK.
    #[arg(short, long)]
    pub yes: bool,
}

fn work_name(value: &str) -> Result<String, String> {
    work::validate_name(value).map(|()| value.to_owned())
}

fn download_rate(value: &str) -> Result<f64, String> {
    match value.parse::<f64>() {
        Ok(n) if n > 0.0 && n.is_finite() => Ok(n),
        _ => Err("use a positive number of MB/s".into()),
    }
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let config = Config::from_env()?;
    let ask = for_flags(args.yes);
    let opts = WorkOptions {
        once: args.once,
        hashing_threads: usize::from(args.hashing_threads),
        clear_progress: args.clear_progress,
        name: args.name,
        idle: args.idle,
        max_size_gib: args.max_size,
        max_download_rate: args.max_download_rate,
        connections: usize::from(args.connections),
        state_dir: None,
    };
    let hooks = Hooks {
        sleep: None,
        progress: Arc::new(ByteBar::new(config.quiet)),
    };
    let code = work::run(&config, ask.as_ref(), opts, hooks).await?;
    Ok(ExitCode::from(code))
}
