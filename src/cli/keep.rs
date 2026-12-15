//! `pf keep`: a model's magnet on the DHT (BEP 44), found by its repo id. The logic lives in
//! `pirateface::keep`; this wires it to the terminal.

use std::io::{IsTerminal, Write};
use std::process::ExitCode;

use pirateface::Config;
use pirateface::api::SiteClient;
use pirateface::dht::Dht;
use pirateface::keep::resolve::Line;
use pirateface::keep::{RESOLVE_TIMEOUT, key, publish, record, resolve, witness};

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(clap::Subcommand)]
pub enum Command {
    /// Add a torrent to the repo id's pointer and keep it fresh.
    ///
    /// Adds the torrent to the pointer for --repo, keeping the entries others published (4 newest
    /// that fit). Without --once it republishes every 30 minutes until Ctrl-C, since DHT nodes drop
    /// items after about 2 hours. Nothing is added to a torrent client and nothing is downloaded.
    /// Keep the files seeded (e.g. `pf seed <magnet> FOLDER`), or the pointer leads nowhere.
    Publish(PublishArgs),
    /// Print Pirate Face's witness record and the magnets the DHT holds for a repo id.
    ///
    /// Prints Pirate Face's newest witness record for the repo id, if it has one, then each entry of
    /// the repo id's DHT pointer with its magnet and how to fetch it (pointer from the DHT; anyone can
    /// write it; your download is checked against this infohash).
    Resolve(ResolveArgs),
}

#[derive(clap::Args)]
pub struct PublishArgs {
    /// A .torrent file, magnet:? URI or bare infohash (40-hex v1, 64-hex v2).
    pub target: String,
    /// Hugging Face id, author/model.
    #[arg(long, required = true)]
    pub repo: String,
    /// A short public note, 80 characters at most.
    #[arg(long)]
    pub note: Option<String>,
    /// Publish once and exit.
    #[arg(long)]
    pub once: bool,
}

#[derive(clap::Args)]
pub struct ResolveArgs {
    /// Hugging Face id, author/model.
    pub repo: String,
    /// Print JSON.
    #[arg(long)]
    pub json: bool,
    /// Also print each witnessed file's sha256.
    #[arg(long)]
    pub files: bool,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    match args.command {
        Command::Publish(a) => run_publish(a).await,
        Command::Resolve(a) => run_resolve(a).await,
    }
}

async fn run_publish(a: PublishArgs) -> anyhow::Result<ExitCode> {
    let config = Config::from_env()?;
    let repo = key::normalize(&a.repo)?;
    if let Some(note) = &a.note {
        let len = note.chars().count();
        if len > record::MAX_NOTE {
            anyhow::bail!("--note is {len} characters; {} at most", record::MAX_NOTE);
        }
    }
    let signing = key::signing_key(&repo);
    let target = key::target(&signing.verifying_key().to_bytes());
    let described = publish::describe(&a.target, &config).await?;
    if let Some(why) = described.note {
        eprintln!("{why}");
    }
    let mut entry = described.entry;
    if let Some(note) = a.note.filter(|n| !n.is_empty()) {
        entry.note = Some(note);
    }
    // PF_NO_DHT: no node is asked, so nothing is stored (the Python session times out to the same end).
    let mut dht = None;
    loop {
        // Made per round until it works: a DNS miss at start is asked again next round.
        if !config.no_dht && dht.is_none() {
            match Dht::new().await {
                Ok(d) => dht = Some(d),
                Err(e) => println!("{target}  not stored: {e}"),
            }
        }
        let stored = match &dht {
            Some(dht) => Some(publish::round(dht, &repo, &signing, &entry).await?),
            None if config.no_dht => Some(record::merge(&[], &repo, &entry).map(|_| (0, 0))?),
            None => None,
        };
        let nodes = match stored {
            Some((_, 0)) => {
                println!("{target}  not stored: no DHT node answered");
                0
            }
            Some((seq, nodes)) => {
                println!("{target}  seq {seq}  stored on {nodes} nodes");
                nodes
            }
            None => 0,
        };
        if a.once {
            return Ok(if nodes > 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        tokio::time::sleep(publish::REPUBLISH).await;
    }
}

/// Escape codes on stdout only when a terminal shows them (the Python client's rule).
fn ansi_stdout() -> bool {
    std::io::stdout().is_terminal()
        && super::render::ansi_env(&crate::config::process_env, cfg!(windows))
}

async fn run_resolve(a: ResolveArgs) -> anyhow::Result<ExitCode> {
    let config = Config::from_env()?;
    let repo = key::normalize(&a.repo)?;
    let site = SiteClient::new(&config)?;
    let w = witness::witness(&site, &repo).await;
    let report = match resolve::withheld(&repo, &w, a.json, a.files) {
        Some(r) => r,
        None => {
            let found = if config.no_dht {
                None
            } else {
                publish::fetch(&Dht::new().await?, &repo, RESOLVE_TIMEOUT).await
            };
            resolve::report(&repo, &w, found, a.json, a.files, ansi_stdout())
        }
    };
    for line in report.lines {
        match line {
            Line::Out(s) => println!("{s}"),
            Line::Err(s) => {
                // The witness block first, even when stdout is a pipe.
                let _ = std::io::stdout().flush();
                eprintln!("{s}");
            }
        }
    }
    Ok(ExitCode::from(report.code))
}
