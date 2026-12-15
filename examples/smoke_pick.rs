//! Picks the smallest seeded model for `scripts/live-smoke.sh`. Live: GETs the real site (lookups and
//! .torrent files only, no key, nothing sent but repo ids).
//!
//! Candidates come from the arguments, else a built-in list of small models. A candidate counts when
//! the site lists it as approved with at least one seeder and serves its .torrent; size is the
//! torrent's total. Prints one tab-separated line: repo, bytes, seeders, infohash, file count.
//!
//!     cargo run --release --example smoke_pick [author/model ...]

use std::process::ExitCode;

use pirateface::api::SiteAnswer;
use pirateface::download::Downloader;
use pirateface::torrent::TorrentMeta;
use pirateface::util::size::human;
use pirateface::{Config, Result};

/// Small public models seen listed on the site. Not authoritative: the site has no list endpoint, so
/// pass your own candidates when these drop off.
const CANDIDATES: &[&str] = &[
    "prajjwal1/bert-tiny",
    "HuggingFaceTB/SmolLM2-135M",
    "HuggingFaceTB/SmolLM2-135M-Instruct",
    "google/gemma-3-270m",
    "distilbert/distilgpt2",
    "Qwen/Qwen3-0.6B",
    "Qwen/Qwen2.5-0.5B-Instruct",
    "openai-community/gpt2",
];

struct Pick {
    repo: String,
    bytes: u64,
    seeders: i64,
    infohash: String,
    files: usize,
}

async fn measure(dl: &Downloader, repo: &str) -> Result<Option<Pick>> {
    let SiteAnswer::Found(entry) = dl.site().lookup(repo, None).await? else {
        return Ok(None);
    };
    let seeders = entry.seeders.unwrap_or(0);
    if entry.status.as_deref() != Some("approved") || seeders < 1 {
        return Ok(None);
    }
    let (Some(torrent), Some(infohash)) = (
        entry.torrent.as_deref(),
        entry
            .infohash
            .as_deref()
            .filter(|h| {
                pirateface::util::patterns::is_hex(h, 40)
                    || pirateface::util::patterns::is_hex(h, 64)
            })
            .map(str::to_ascii_lowercase),
    ) else {
        return Ok(None);
    };
    let Some(data) = dl.site().torrent_bytes(torrent).await? else {
        return Ok(None);
    };
    let meta = TorrentMeta::parse(&data)?;
    Ok(Some(Pick {
        repo: repo.to_owned(),
        bytes: meta.total_size(),
        seeders,
        infohash,
        files: meta.files.len(),
    }))
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let candidates: Vec<&str> = if args.is_empty() {
        CANDIDATES.to_vec()
    } else {
        args.iter().map(String::as_str).collect()
    };
    let dl = match Config::from_env().and_then(Downloader::new) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut best: Option<Pick> = None;
    for repo in candidates {
        match measure(&dl, repo).await {
            Ok(Some(p)) => {
                eprintln!(
                    "  {repo}: {} in {} files, {} seeders",
                    human(p.bytes),
                    p.files,
                    p.seeders
                );
                if best.as_ref().is_none_or(|b| p.bytes < b.bytes) {
                    best = Some(p);
                }
            }
            Ok(None) => eprintln!("  {repo}: not listed, not approved or no seeders"),
            Err(e) => eprintln!("  {repo}: {e}"),
        }
    }
    match best {
        Some(p) => {
            println!(
                "{}\t{}\t{}\t{}\t{}",
                p.repo, p.bytes, p.seeders, p.infohash, p.files
            );
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("error: no candidate is listed with a seeder; pass other repos");
            ExitCode::FAILURE
        }
    }
}
