//! `pf smart-seed` (and `pf seed --budget`): pledge a disk budget; download and seed the most-needed
//! model files.

use std::path::PathBuf;
use std::process::ExitCode;

use pirateface::util::size::{parse_budget, parse_rate_mbps};

pub const ABOUT: &str = "Smart Seeding pledges a disk budget. The node downloads the individual model files the network needs most -- ranked by scarcity and demand -- into a dedicated folder, and seeds them from there. It re-checks the plan about every 45 minutes and evicts only the files the plan names, and only when higher-priority files need the space. Files are only ever placed inside the Smart Seeding directory; user download folders are never touched. Keeps running to keep seeding; Ctrl-C stops it.";

#[derive(clap::Args)]
pub struct Args {
    /// Disk space to pledge: a size like 200G or 1.5T (binary units), or a whole number of bytes.
    #[arg(long, value_name = "SIZE", value_parser = parse_budget)]
    pub budget: u64,
    #[command(flatten)]
    pub opts: Opts,
}

/// The options `pf seed --budget` shares with `pf smart-seed`.
#[derive(clap::Args, Default)]
pub struct Opts {
    /// The Smart Seeding directory (default: a fleet subdirectory of the CLI's cache directory).
    #[arg(long, value_name = "PATH")]
    pub dir: Option<PathBuf>,
    /// Cap Smart Seeding's download at this many decimal MB/s (default: unlimited).
    #[arg(long, value_name = "MB/s", value_parser = parse_rate_mbps)]
    pub max_down: Option<u32>,
    /// Cap Smart Seeding's upload at this many decimal MB/s (default: unlimited).
    #[arg(long, value_name = "MB/s", value_parser = parse_rate_mbps)]
    pub max_up: Option<u32>,
}

impl Opts {
    pub fn any(&self) -> bool {
        self.dir.is_some() || self.max_down.is_some() || self.max_up.is_some()
    }
}

#[cfg(feature = "torrent")]
pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    use std::sync::Arc;

    use pirateface::fleet::{Msg, Options};

    let config = pirateface::Config::from_env()?;
    let renderer = super::render::Renderer::new(config.quiet, false);
    let events = renderer.sink();
    // Notes go to stdout and pauses to stderr, as the Python client prints them; progress is stderr.
    let sink: pirateface::fleet::Sink = Arc::new(move |msg| match msg {
        Msg::Out(line) => println!("{}", pirateface::util::text::printable(&line)),
        Msg::Err(line) => eprintln!("{}", pirateface::util::text::printable(&line)),
        Msg::Event(e) => events(e),
    });
    let opts = Options {
        budget: args.budget,
        dir: args.opts.dir,
        max_down: args.opts.max_down,
        max_up: args.opts.max_up,
    };
    match pirateface::fleet::run(config, opts, sink).await? {}
}

#[cfg(not(feature = "torrent"))]
pub async fn run(_args: Args) -> anyhow::Result<ExitCode> {
    anyhow::bail!("this build has no BitTorrent engine (built without the `torrent` feature)")
}
