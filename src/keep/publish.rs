//! `pf keep publish`: merge this torrent into the repo id's pointer, then put it.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ed25519_dalek::SigningKey;

use super::key::SALT;
use super::record::{self, Entry, MAX_NAME};
use crate::config::{Config, MAX_TORRENT_BYTES};
use crate::dht::Dht;
use crate::error::{Error, Result};
use crate::torrent::{Magnet, TorrentMeta};
use crate::util::patterns::is_hex;

/// DHT nodes drop an item after about 2 hours.
pub const REPUBLISH: Duration = Duration::from_secs(30 * 60);
const GET_TIMEOUT: Duration = Duration::from_secs(30);
const PUT_TIMEOUT: Duration = Duration::from_secs(60);

/// What was published for: the entry, plus a note for stderr when the file list could not be had.
pub struct Described {
    pub entry: Entry,
    pub note: Option<&'static str>,
}

/// A magnet for a magnet URI or a bare infohash; None for anything else.
pub fn target_magnet(target: &str) -> Option<Magnet> {
    let t = target.trim();
    if t.len() >= 8 && t.is_char_boundary(8) && t[..8].eq_ignore_ascii_case("magnet:?") {
        return Magnet::parse(t).ok();
    }
    let lower = Some(t.to_ascii_lowercase());
    if is_hex(t, 40) {
        return Some(Magnet {
            v1: lower,
            ..Magnet::default()
        });
    }
    if is_hex(t, 64) {
        return Some(Magnet {
            v2: lower,
            ..Magnet::default()
        });
    }
    None
}

fn read_torrent(target: &str) -> Result<TorrentMeta> {
    let bad = |e: &dyn std::fmt::Display| {
        Error::Invalid(format!("{target} is not a valid .torrent file: {e}"))
    };
    let len = std::fs::metadata(target).map_err(|e| bad(&e))?.len();
    if len > MAX_TORRENT_BYTES as u64 {
        return Err(bad(&format!("over {MAX_TORRENT_BYTES} bytes")));
    }
    let data = std::fs::read(target).map_err(|e| bad(&e))?;
    TorrentMeta::parse(&data).map_err(|e| bad(&e))
}

/// The torrent's file list from peers, or None (and why) when it can't be had in time.
#[cfg(feature = "torrent")]
async fn fetch_meta(
    config: &Config,
    m: &Magnet,
) -> Result<std::result::Result<TorrentMeta, &'static str>> {
    if m.v1.is_none() {
        return Ok(Err(V2_ONLY));
    }
    let swarm = crate::swarm::Swarm::new(std::sync::Arc::new(config.clone())).await?;
    let got = swarm.metadata(m).await;
    swarm.session().stop().await;
    match got {
        Ok(meta) => Ok(Ok(meta)),
        Err(Error::Timeout(_)) => Ok(Err(TIMED_OUT)),
        Err(e) => Err(e),
    }
}

#[cfg(not(feature = "torrent"))]
async fn fetch_meta(
    _: &Config,
    _: &Magnet,
) -> Result<std::result::Result<TorrentMeta, &'static str>> {
    Ok(Err(NO_ENGINE))
}

#[cfg(feature = "torrent")]
const TIMED_OUT: &str = "no peer sent the file list in time: publishing the infohash and name only";
#[cfg(feature = "torrent")]
const V2_ONLY: &str =
    "this engine can't fetch a v2-only magnet's file list: publishing the infohash and name only";
#[cfg(not(feature = "torrent"))]
const NO_ENGINE: &str = "this build has no BitTorrent engine to fetch the file list: publishing the infohash and name only";

/// The entry for a .torrent file, magnet or infohash. A magnet's file list comes from peers when one
/// sends it in time; otherwise the entry is the infohash and the magnet's name.
pub async fn describe(target: &str, config: &Config) -> Result<Described> {
    let mut note = None;
    let mut e = if target.to_lowercase().ends_with(".torrent") && Path::new(target).is_file() {
        record::from_meta(&read_torrent(target)?)
    } else if let Some(m) = target_magnet(target) {
        match fetch_meta(config, &m).await? {
            Ok(meta) => record::from_meta(&meta),
            Err(why) => {
                note = Some(why);
                Entry {
                    ih: m.v1,
                    ih2: m.v2,
                    n: m.name.filter(|n| !n.is_empty()),
                    ..Entry::default()
                }
            }
        }
    } else {
        return Err(Error::Invalid(format!(
            "{target} is neither a .torrent file, a magnet:? URI or a bare infohash (40-hex v1, 64-hex v2)"
        )));
    };
    e.at = Some(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    );
    // Readers drop an entry with a longer name.
    let cut =
        e.n.as_deref()
            .and_then(|n| n.char_indices().nth(MAX_NAME))
            .map(|(at, _)| at);
    if let (Some(n), Some(at)) = (e.n.as_mut(), cut) {
        n.truncate(at);
    }
    Ok(Described { entry: e, note })
}

/// One publish: read the current pointer, merge the entry in, put it with the next seq.
/// Returns (seq, nodes that stored it).
pub async fn round(dht: &Dht, repo: &str, key: &SigningKey, entry: &Entry) -> Result<(i64, usize)> {
    let pk = key.verifying_key().to_bytes();
    let found = dht.get_mutable(&pk, SALT, GET_TIMEOUT).await;
    let current = found.item.as_ref().map_or(&[][..], |i| i.value.as_slice());
    let value = record::merge(current, repo, entry)?;
    let seq = found.next_seq();
    let stored = dht
        .put_mutable(key, SALT, &value, seq, &found, PUT_TIMEOUT)
        .await;
    Ok((seq, stored))
}

/// The newest pointer the DHT holds for a normalized repo id, as (seq, value).
pub async fn fetch(dht: &Dht, repo: &str, timeout: Duration) -> Option<(i64, Vec<u8>)> {
    let pk = super::key::signing_key(repo).verifying_key().to_bytes();
    let item = dht.get_mutable(&pk, SALT, timeout).await.item?;
    Some((item.seq, item.value))
}
