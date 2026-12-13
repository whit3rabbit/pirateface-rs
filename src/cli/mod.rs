//! The `pf` command line. Mirrors the Python client's commands and flags.

mod download;
mod index;
mod render;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

const ABOUT: &str = "Get a model from Pirate Face seeders, checked against Hugging Face, with Hugging Face as the fallback.

  pf download <repo|magnet>    swarm, then Hugging Face -- or the DHT from a magnet
  pf index [--sync]            show the cached magnet index, or mirror it now
  pf find-model FILE           what listed models hold this file (sha256)";

#[derive(Parser)]
#[command(name = "pf", version, about = ABOUT, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Get a model into the Hugging Face cache (or --local-dir).
    Download(download::Args),
    /// The cached magnet index: what lets a download start while Pirate Face is down.
    Index(index::IndexArgs),
    /// What listed model does this local file belong to (sha256, files of 1 MiB or more).
    FindModel(index::FindArgs),
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    match cli.command {
        Command::Download(args) => download::run(args).await,
        Command::Index(args) => index::index(args).await,
        Command::FindModel(args) => index::find_model(args).await,
    }
}

/// Entry point shared by the `pf` and `pirateface` binaries.
pub fn main() -> ExitCode {
    let cli = Cli::parse();
    let filter = if pirateface::config::flag("PF_DEBUG") {
        "info,pirateface=debug"
    } else {
        "off,pirateface=warn"
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("PF_LOG").unwrap_or_else(|_| filter.into()),
        )
        .with_writer(std::io::stderr)
        .try_init();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(async {
        tokio::select! {
            result = run(cli) => match result {
                Ok(code) => code,
                Err(e) => {
                    eprintln!("error: {e:#}");
                    ExitCode::FAILURE
                }
            },
            _ = tokio::signal::ctrl_c() => {
                eprintln!("\nStopped.");
                ExitCode::from(130)
            }
        }
    })
}

#[cfg(feature = "torrent")]
async fn magnet_download(
    dl: &pirateface::download::Downloader,
    magnet: pirateface::torrent::Magnet,
    local_dir: Option<std::path::PathBuf>,
    save_torrent: Option<std::path::PathBuf>,
) -> anyhow::Result<ExitCode> {
    let top = pirateface::swarm::download_magnet(dl, &magnet, local_dir, save_torrent).await?;
    println!("{}", top.display());
    Ok(ExitCode::SUCCESS)
}

#[cfg(not(feature = "torrent"))]
async fn magnet_download(
    _: &pirateface::download::Downloader,
    _: pirateface::torrent::Magnet,
    _: Option<std::path::PathBuf>,
    _: Option<std::path::PathBuf>,
) -> anyhow::Result<ExitCode> {
    anyhow::bail!("this build has no BitTorrent engine (built without the `torrent` feature)")
}
