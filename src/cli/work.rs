//! `pf work`: build torrents for queued model requests, streamed from Hugging Face.

use std::io::IsTerminal;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};
use pirateface::Config;
use pirateface::work::{self, Hooks, WorkOptions, WorkProgress};

use super::ask::for_flags;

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
    let ok = (1..=24).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(value.to_owned())
    } else {
        Err("use 1 to 24 letters, digits, dots, underscores or hyphens".into())
    }
}

fn download_rate(value: &str) -> Result<f64, String> {
    match value.parse::<f64>() {
        Ok(n) if n > 0.0 && n.is_finite() => Ok(n),
        _ => Err("use a positive number of MB/s".into()),
    }
}

/// Byte progress of one job on stderr, only on a terminal and not under PF_QUIET (as tqdm is).
struct Bar(Mutex<Option<ProgressBar>>, bool);

impl WorkProgress for Bar {
    fn start(&self, total: u64) {
        if !self.1 {
            return;
        }
        let style = ProgressStyle::with_template(
            "{bytes}/{total_bytes} {wide_bar} {binary_bytes_per_sec} {eta}",
        )
        .unwrap_or_else(|_| ProgressStyle::default_bar());
        let bar = ProgressBar::with_draw_target(Some(total), ProgressDrawTarget::stderr())
            .with_style(style);
        if let Ok(mut b) = self.0.lock() {
            *b = Some(bar);
        }
    }

    fn advance(&self, bytes: u64) {
        if let Some(b) = self.0.lock().ok().as_ref().and_then(|b| b.as_ref()) {
            b.inc(bytes);
        }
    }

    fn reuse(&self, bytes: u64) {
        // Counted as done, not as downloaded: the rate shows only what streams now.
        if let Some(b) = self.0.lock().ok().as_ref().and_then(|b| b.as_ref()) {
            b.inc(bytes);
            b.reset_eta();
        }
    }

    fn finish(&self) {
        if let Some(b) = self.0.lock().ok().and_then(|mut b| b.take()) {
            b.finish_and_clear();
        }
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
    let shown = !config.quiet && std::io::stderr().is_terminal();
    let hooks = Hooks {
        sleep: None,
        progress: Arc::new(Bar(Mutex::new(None), shown)),
    };
    let code = work::run(&config, ask.as_ref(), opts, hooks).await?;
    Ok(ExitCode::from(code))
}
