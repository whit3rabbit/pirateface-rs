//! `pf dedupe` and `pf origin`: local-file reports.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::ExitCode;

use pirateface::api::SiteClient;
use pirateface::config::trust_api_base;
use pirateface::{Config, Error, dedupe, origin};

#[derive(clap::Args)]
pub struct DedupeArgs {
    /// Hardlink duplicates onto the shared store (default: dry run).
    #[arg(long)]
    pub apply: bool,
    /// Hugging Face cache root (default: $HF_HUB_CACHE or ~/.cache/huggingface/hub).
    #[arg(long, value_name = "CACHE")]
    pub cache: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct OriginArgs {
    /// File(s) and folder(s) (folders searched recursively).
    #[arg(required = true)]
    pub paths: Vec<PathBuf>,
    /// Offline: a trust-index.jsonl.gz (no network calls).
    #[arg(long, value_name = "PATH")]
    pub index: Option<PathBuf>,
    /// Print JSON instead of one line per file.
    #[arg(long)]
    pub json: bool,
    /// Include files under 1 MiB (default: skipped).
    #[arg(long)]
    pub all: bool,
}

fn print_all(lines: Vec<String>) {
    for line in lines {
        println!("{line}");
    }
}

pub async fn dedupe(args: DedupeArgs) -> anyhow::Result<ExitCode> {
    let root = args.cache.unwrap_or_else(dedupe::default_root);
    // Hashing reads whole blobs: keep it off the async workers.
    let scan = match tokio::task::spawn_blocking(move || dedupe::scan(&root)).await? {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return Ok(ExitCode::FAILURE);
        }
    };
    print_all(dedupe::report_lines(&scan, args.apply));
    if args.apply && !scan.is_clean() {
        let (scan, applied) = tokio::task::spawn_blocking(move || {
            let applied = dedupe::apply(&scan, &mut |m| eprintln!("{m}"));
            (scan, applied)
        })
        .await?;
        print_all(dedupe::applied_lines(&scan, &applied));
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn origin(args: OriginArgs) -> anyhow::Result<ExitCode> {
    let OriginArgs {
        paths,
        index,
        json,
        all,
    } = args;
    let collected = tokio::task::spawn_blocking(move || {
        origin::collect(&paths, all, &mut |m| eprintln!("{m}"))
    })
    .await?;
    if collected.hashed.is_empty() {
        return Ok(ExitCode::FAILURE);
    }
    let digests = collected.digests();
    let origins = match index {
        Some(path) => {
            let wanted: HashSet<String> = digests.into_iter().collect();
            let shown = path.display().to_string();
            let loaded = tokio::task::spawn_blocking(move || {
                origin::load_index(&path, &wanted, &mut |m| eprintln!("{m}"))
            })
            .await?;
            match loaded {
                Ok(rows) => rows,
                Err(e) => {
                    eprintln!("error: could not read {shown} ({e})");
                    return Ok(ExitCode::FAILURE);
                }
            }
        }
        None => match live(&digests).await {
            Ok(rows) => rows,
            Err(e) => {
                // Site down, refused or unreadable: report, never crash.
                eprintln!(
                    "error: could not reach the trust API ({e}). Use --index with a trust-index.jsonl.gz for offline."
                );
                return Ok(ExitCode::FAILURE);
            }
        },
    };
    let findings = origin::findings(&collected.hashed, &origins);
    if json {
        println!("{}", origin::to_json(&findings));
    } else {
        print_all(origin::to_lines(&findings));
    }
    Ok(if origin::failed(&findings, collected.errors) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// The trust API at `PF_API_BASE`, else `PF_API`. The error text is what goes inside the parentheses.
async fn live(digests: &[String]) -> Result<HashMap<String, Vec<origin::Json>>, String> {
    let mut config = Config::from_env().map_err(|e| e.to_string())?;
    if let Some(base) = trust_api_base() {
        config.api = base;
    }
    let client = SiteClient::new(&config).map_err(|e| e.to_string())?;
    origin::lookup_live(&client, digests)
        .await
        .map_err(|e| match e {
            Error::Unreachable(m) | Error::Unreadable(m) => m,
            other => other.to_string(),
        })
}
