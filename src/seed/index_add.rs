//! Seeding the magnet index: keep its seeders on the newest weekly build, and `pf index --add`.
//! Each build is a new torrent, but it holds every earlier shard byte for byte, so the newest build
//! added over an older build's folder only downloads the new shards.

use crate::clients::{self, Named, is_pirateface};
use crate::download::Downloader;
use crate::error::Result;
use crate::index::{INDEX_REPO, NAME, is_index_file};
use crate::torrent::TorrentMeta;

/// Magnets per add call, so 100k of them stay a handful of HTTP requests, not one huge body.
#[cfg(feature = "torrent")]
pub const BATCH: usize = 100;

/// Whether a torrent called NAME is an index build: Pirate Face trackers, only the license and shards.
fn is_build(n: &Named) -> bool {
    is_pirateface(&n.trackers) && !n.paths.is_empty() && n.paths.iter().all(|p| is_index_file(p))
}

/// Add the newest build, announcing to `mine` too, next to the builds a client already seeds.
/// Safe to re-run: a client that already has it is left alone.
pub async fn add_newest(dl: &Downloader, mine: &str) -> Result<()> {
    let site = dl.site();
    let data = super::quant::torrent_file(site, INDEX_REPO, None)
        .await
        .ok()
        .flatten();
    let Some(data) = data else {
        println!(
            "    Magnet index: could not get the newest build from {}; trying again next run.",
            dl.config().api
        );
        return Ok(());
    };
    let mut trackers: Vec<String> = crate::api::TRACKERS.iter().map(|t| t.to_string()).collect();
    trackers.push(mine.to_owned());
    let data = super::package::with_trackers(&data, &trackers)?;
    let meta = TorrentMeta::parse(&data)?;
    for c in clients::running().await {
        let folders: Vec<String> = c
            .torrents_named(NAME)
            .await?
            .into_iter()
            .filter(is_build)
            .map(|n| n.save_path)
            .collect();
        let Some(folder) = folders.first() else {
            continue;
        };
        if c.has(&meta.info_hash_v1).await? {
            println!(
                "    {}: already seeds the newest magnet index build.",
                c.name()
            );
            continue;
        }
        c.add(&data, folder).await?;
        if let Some(v2) = meta.info_hash_v2.as_deref().filter(|_| c.is_v2()) {
            c.force_start(v2).await?; // a full queue would leave it waiting and never fetch the new shards
        }
        println!(
            "    {}: added the newest magnet index build in {folder}. It finds the shards you have.",
            c.name()
        );
    }
    Ok(())
}

#[cfg(feature = "torrent")]
fn with_tracker(magnet: &str, tracker: &str) -> String {
    let q = percent_encoding::utf8_percent_encode(tracker, crate::index::shards::QUOTE);
    format!("{magnet}&tr={q}")
}

/// `pf index --add`: every magnet in the current index build, into a v2-capable client.
#[cfg(feature = "torrent")]
pub async fn add_index(dl: &Downloader, ask: &dyn crate::prompt::Ask) -> Result<bool> {
    // Check what the user needs before any work: the keyed tracker, then a v2 client that answers.
    let mine = crate::account::seeding_tracker_or_fail(dl.site()).await?;
    let client = clients::v2_client_or_fail().await?;
    crate::index::mirror::sync(dl).await?;
    let parsed = crate::index::mirror::load(dl.config()).await;
    if parsed.broken {
        println!(
            "a removals list could not be read, so nothing can be added: run `pf index --sync`"
        );
        return Ok(false);
    }
    if parsed.entries.is_empty() {
        println!("the cached index lists no magnets; nothing to add.");
        return Ok(true);
    }
    let present = client.all_infohashes().await?;
    let todo: Vec<&str> = parsed
        .entries
        .values()
        .filter(|e| !present.contains(&e.infohash.to_lowercase()))
        .map(|e| e.magnet.as_str())
        .collect();
    let already = parsed.entries.len() - todo.len();
    let done = |added: usize| match already {
        0 => println!("added {added}, already had 0."),
        n => println!(
            "added {added}, already had {n} (run `pf seed --update-trackers` to put your tracker on those)."
        ),
    };
    if todo.is_empty() {
        done(0);
        return Ok(true);
    }
    println!(
        "==> Adding {} magnets from the index build {} to {}",
        todo.len(),
        parsed.build.as_deref().unwrap_or("?"),
        client.name()
    );
    let prompt = format!(
        "    Each model downloads in full, so this needs a lot of disk. Type yes to add all {}: ",
        todo.len()
    );
    if !ask.confirm(&prompt)? {
        println!("Nothing added.");
        return Ok(false);
    }
    let mut added = 0;
    for chunk in todo.chunks(BATCH) {
        let batch: Vec<String> = chunk.iter().map(|m| with_tracker(m, &mine)).collect();
        if let Err(e) = client.add_magnets(&batch).await {
            if added > 0 {
                println!("    added {added} of {} so far", todo.len());
            }
            return Err(crate::error::Error::Refused(e.to_string()));
        }
        added += chunk.len();
        println!("    added {added} of {}", todo.len());
    }
    done(added);
    Ok(true)
}
