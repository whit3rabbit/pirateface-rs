//! The `pf` command line. Mirrors the Python client's commands and flags.

mod ask;
mod dashboard;
mod download;
mod fleet;
mod index;
mod keep;
mod misc;
mod render;
mod seed;
mod style;
mod total;
mod upload;
mod work;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use pirateface::util::text::printable;

const ABOUT: &str = "Get a model, seed it, then add the layers the swarm can use.

  pf download <repo|magnet>    swarm, then Hugging Face -- or the DHT from a magnet
  pf seed <repo|magnet>        seed the listing, or submit it -- a magnet or infohash, no site
  pf seed --update-per-file    per-file swarms for what you already seed
  pf seed --upgrade org/model  v1 only becomes hybrid v1+v2
  pf work --once               one queued model, from Hugging Face
  pf seed --budget SIZE        pledge disk; seed the most-needed files (pf smart-seed)
  pf restore PATH              put a .torrent back on a listing
  pf index [--sync|--add]      show the cached index, mirror it, or add it to a torrent client
  pf keep publish|resolve      a magnet pointer on the DHT, found by repo id
  pf find-model FILE           what listed models hold this file (sha256)
  pf origin <path...>          where local model files came from (--index for offline)
  pf dedupe                    find duplicate Hugging Face cache blobs (--apply to hardlink)";

#[derive(Parser)]
#[command(name = "pf", version, about = ABOUT, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Preview the download dashboard with simulated data, offline.
    Preview,
    /// Get a model into the Hugging Face cache (or --local-dir).
    Download(download::Args),
    /// Seed it on Pirate Face, or submit it and seed it. Files are only read, never changed or uploaded.
    Seed(seed::Args),
    /// Package a folder and submit the listing (hybrid torrent, checked against Hugging Face).
    Submit(upload::SubmitCli),
    /// Build the next queued model, streamed from Hugging Face.
    ///
    /// Leases one queued model from Pirate Face, streams its files from Hugging Face through memory,
    /// builds the hybrid torrent and submits it. No model bytes are written to disk; a private
    /// checkpoint stores hashes and progress so an interrupted run can resume. Loops until stopped
    /// (Ctrl-C).
    Work(work::Args),
    /// Pledge a disk budget; download and seed the most-needed model files.
    #[command(long_about = fleet::ABOUT)]
    SmartSeed(fleet::Args),
    /// Put a missing .torrent back on a listing (only the info dict is sent).
    Restore(upload::RestoreCli),
    /// The cached magnet index: what lets a download start while Pirate Face is down.
    Index(index::IndexArgs),
    /// What listed model does this local file belong to (sha256, files of 1 MiB or more).
    FindModel(index::FindArgs),
    /// Find duplicate Hugging Face cache blobs (shared store vs old per-repo blobs).
    ///
    /// Reports per-repo cache blobs whose content is already in the cross-repo shared blob store,
    /// and with --apply hardlinks them onto the shared blobs. Dry run by default.
    Dedupe(misc::DedupeArgs),
    /// Report where local files came from (sha256, Level-1 origin).
    ///
    /// Hashes each file (file or directory, recursive) to sha256 and reports where each file came
    /// from: HF, ModelScope, Ollama or lab. Default: the site's trust API. --index: fully offline,
    /// no network.
    Origin(misc::OriginArgs),
    /// Publish or find a model's magnet on the DHT by its repo id.
    ///
    /// A pointer from a repo id to a torrent, stored on the BitTorrent DHT (BEP 44) under a key
    /// anyone can derive from the id. It keeps a model findable after it leaves Hugging Face. Anyone
    /// can write it; your torrent client checks every piece against the infohash it names.
    Keep(keep::Args),
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    match cli.command {
        Command::Preview => {
            dashboard::preview().await;
            Ok(ExitCode::SUCCESS)
        }
        Command::Download(args) => download::run(args).await,
        Command::Seed(args) => seed::run(args).await,
        Command::Submit(args) => upload::submit(args).await,
        Command::Work(args) => work::run(args).await,
        Command::SmartSeed(args) => fleet::run(args).await,
        Command::Restore(args) => upload::restore(args).await,
        Command::Index(args) => index::index(args).await,
        Command::FindModel(args) => index::find_model(args).await,
        Command::Dedupe(args) => misc::dedupe(args).await,
        Command::Origin(args) => misc::origin(args).await,
        Command::Keep(args) => keep::run(args).await,
    }
}

/// PF_LOG (a tracing filter) wins; else PF_DEBUG picks debug logs; else warnings from pf only.
fn log_filter(env: crate::config::Env) -> tracing_subscriber::EnvFilter {
    let fallback = if crate::config::flag_in(env, "PF_DEBUG") {
        "info,pirateface=debug"
    } else {
        "off,pirateface=warn"
    };
    crate::config::env_text(env, "PF_LOG")
        .and_then(|v| tracing_subscriber::EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| fallback.into())
}

/// Entry point shared by the `pf` and `pirateface` binaries.
pub fn main() -> ExitCode {
    let cli = Cli::parse();
    let _ = tracing_subscriber::fmt()
        .with_env_filter(log_filter(&crate::config::process_env))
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
    let code = runtime.block_on(async {
        let run = run(cli);
        tokio::pin!(run);
        tokio::select! {
            result = &mut run => match result {
                Ok(code) => code,
                Err(e) => {
                    // Errors carry site and Hugging Face text: escape terminal controls.
                    eprintln!("error: {}", printable(&format!("{e:#}")));
                    ExitCode::FAILURE
                }
            },
            _ = tokio::signal::ctrl_c() => {
                CANCEL.cancel();
                // A seed recheck stopped now would leave a stopped torrent on links to model files:
                // let it remove that torrent first. A second Ctrl-C does not wait.
                if pirateface::clients::cleanup_pending() {
                    eprintln!("\nStopping: removing the torrent pf added for its recheck...");
                    tokio::select! {
                        _ = tokio::time::timeout(CLEANUP_GRACE, &mut run) => {}
                        _ = tokio::signal::ctrl_c() => {}
                    }
                }
                eprintln!("\nStopped.");
                ExitCode::from(130)
            }
        }
    });
    // Dropping the runtime waits for every started spawn_blocking task, and a Ctrl-C leaves hashing
    // (seed, submit, origin, ...) running with nothing to stop it. Writes are atomic, so the process
    // may end with that work unfinished.
    runtime.shutdown_timeout(SHUTDOWN_GRACE);
    code
}

/// Cancelled on Ctrl-C. Commands that clean up on a cancel (seed rechecks) watch it.
pub(crate) static CANCEL: std::sync::LazyLock<tokio_util::sync::CancellationToken> =
    std::sync::LazyLock::new(tokio_util::sync::CancellationToken::new);

/// How long a Ctrl-C waits for a recheck to remove the torrent it added.
const CLEANUP_GRACE: std::time::Duration = std::time::Duration::from_secs(15);

/// How long `pf` waits for blocking work after the command ends or is stopped.
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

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

#[cfg(test)]
mod tests {
    use super::log_filter;
    use crate::config::test_env;

    fn filter(env: &[(&str, &str)]) -> String {
        log_filter(&test_env(env)).to_string()
    }

    #[test]
    fn pf_log_wins_then_pf_debug() {
        assert!(filter(&[]).contains("pirateface=warn"));
        assert!(filter(&[("PF_DEBUG", "1")]).contains("pirateface=debug"));
        let custom = filter(&[("PF_DEBUG", "1"), ("PF_LOG", "librqbit=trace")]);
        assert!(
            custom.contains("librqbit=trace") && !custom.contains("pirateface=debug"),
            "{custom}"
        );
        // A filter tracing cannot parse falls back instead of failing.
        assert!(filter(&[("PF_LOG", "a=b=c")]).contains("pirateface=warn"));
    }
}
