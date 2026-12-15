//! `pf index [--sync]` (the cached magnet index) and `pf find-model FILE` (sha256 -> listed models).

use std::path::PathBuf;
use std::process::ExitCode;

use pirateface::config::MIN_FILE_BYTES;
use pirateface::download::Downloader;
use pirateface::index;
use pirateface::util::size::human;
use pirateface::util::text::printable;
use pirateface::{Config, Error};

#[derive(clap::Args)]
pub struct IndexArgs {
    /// Mirror the index torrent's shards into the cache now.
    #[arg(long, conflicts_with = "add")]
    sync: bool,
    /// Add every magnet in the index to qBittorrent or spill, your seeding tracker on each new one.
    #[arg(long)]
    add: bool,
    /// Skip the prompt (every model downloads in full, needing a lot of disk).
    #[arg(short, long)]
    yes: bool,
}

#[derive(clap::Args)]
pub struct FindArgs {
    /// The local file to identify.
    file: PathBuf,
}

fn aligned(rows: &[(&str, String)]) {
    for (label, value) in rows {
        println!("{label:<10}{value}");
    }
}

pub async fn index(args: IndexArgs) -> anyhow::Result<ExitCode> {
    let config = Config::from_env()?;
    let dl = Downloader::new(config.clone())?;
    if args.add {
        return add(&dl, args.yes).await;
    }
    let date = if args.sync {
        sync(&dl).await
    } else {
        Ok(index::shards::dates(&index::shards_dir(&config)).pop())
    };
    let date = match date {
        Ok(d) => d,
        Err(e) => {
            println!("could not read the index: {}", printable(&e.to_string()));
            return Ok(ExitCode::FAILURE);
        }
    };
    let Some(date) = date else {
        println!("no cached index yet: run `pf index --sync` once, while Pirate Face is reachable");
        return Ok(ExitCode::FAILURE);
    };
    let parsed = {
        let c = config.clone();
        tokio::task::spawn_blocking(move || index::summary(&c)).await?
    };
    if parsed.broken {
        println!(
            "a removals list could not be read, so this copy answers nothing: run `pf index --sync`"
        );
        return Ok(ExitCode::FAILURE);
    }
    let models = parsed.models;
    let mut rows = vec![
        ("build", date),
        ("models", models.to_string()),
        ("in", index::shards_dir(&config).display().to_string()),
    ];
    if models == 0 {
        rows.push((
            "next",
            "run `pf index --sync` if this should not be empty".into(),
        ));
    }
    let state = index::state(&config);
    let mirrored = state.magnet.as_deref().and_then(index::shards::infohash_of);
    if let (Some((_, v1)), Some(m)) = (index::published(dl.site()).await, mirrored)
        && v1 != m
    {
        rows.push((
            "next",
            "a newer build is available: run `pf index --sync`".into(),
        ));
    }
    if let Some(t) = state.synced {
        rows.push(("mirrored", ago(t)));
    }
    aligned(&rows);
    Ok(ExitCode::SUCCESS)
}

/// "3 hours ago": no date library for one line of output.
fn ago(unix: f64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let secs = (now - unix).max(0.0) as u64;
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{} minutes ago", secs / 60),
        3600..86400 => format!("{} hours ago", secs / 3600),
        _ => format!("{} days ago", secs / 86400),
    }
}

#[cfg(feature = "torrent")]
async fn sync(dl: &Downloader) -> pirateface::Result<Option<String>> {
    index::mirror::sync(dl).await
}

#[cfg(not(feature = "torrent"))]
async fn sync(_: &Downloader) -> pirateface::Result<Option<String>> {
    Err(Error::Unavailable(
        "this build has no BitTorrent engine (built without the `torrent` feature)".into(),
    ))
}

/// Exit 0 when a listed model holds the file, 1 otherwise (no match is an answer, never a guess).
pub async fn find_model(args: FindArgs) -> anyhow::Result<ExitCode> {
    let path = args.file;
    let size = match std::fs::metadata(&path) {
        Ok(m) if m.is_file() => m.len(),
        _ => {
            eprintln!("error: {} is not a file", path.display());
            return Ok(ExitCode::FAILURE);
        }
    };
    if size < MIN_FILE_BYTES {
        eprintln!(
            "error: {} is under {} MiB; too small to identify by sha256",
            path.display(),
            MIN_FILE_BYTES >> 20
        );
        return Ok(ExitCode::FAILURE);
    }
    let p = path.clone();
    let digest =
        match tokio::task::spawn_blocking(move || pirateface::util::hash::sha256_file(&p)).await? {
            Ok(d) => d,
            Err(e) => {
                eprintln!("error: {} could not be read ({e})", path.display());
                return Ok(ExitCode::FAILURE);
            }
        };
    eprintln!("hash: {digest}");
    let dl = Downloader::new(Config::from_env()?)?;
    let rows = match dl
        .site()
        .rows_by_sha256(std::slice::from_ref(&digest))
        .await
    {
        Ok(mut m) => m.remove(&digest).unwrap_or_default(),
        Err(e @ (Error::Unreachable(_) | Error::Unreadable(_))) => {
            eprintln!("error: {}", printable(&e.to_string()));
            return Ok(ExitCode::FAILURE);
        }
        Err(e) => return Err(e.into()),
    };
    if rows.is_empty() {
        eprintln!("no listed model holds this file");
        return Ok(ExitCode::FAILURE);
    }
    for row in rows {
        let size = row
            .length
            .and_then(|l| u64::try_from(l).ok())
            .map_or("?".into(), human);
        let info = row
            .infohash
            .as_deref()
            .map_or("?".into(), |h| h.chars().take(12).collect::<String>());
        println!(
            "{}  {}  ({size}, {})",
            printable(&row.repo_id),
            printable(&row.path),
            printable(&info)
        );
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(feature = "torrent")]
async fn add(dl: &Downloader, yes: bool) -> anyhow::Result<ExitCode> {
    let ask = super::ask::for_flags(yes);
    let ok = pirateface::seed::add_index(dl, ask.as_ref()).await?;
    Ok(if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[cfg(not(feature = "torrent"))]
async fn add(_: &Downloader, _: bool) -> anyhow::Result<ExitCode> {
    anyhow::bail!("this build has no BitTorrent engine (built without the `torrent` feature)")
}
