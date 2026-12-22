//! What the swarm knows about a repo: the site's entry, its .torrent (cached by v1 infohash) and the
//! web seeds this client is willing to contact.

use std::collections::BTreeMap;

use super::Downloader;
use super::events::{Event, EventSink};
use super::plan::{Plan, PlannedFile};
use crate::api::{Entry, SiteAnswer, SiteClient};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::net::same_origin;
use crate::torrent::{Magnet, TorrentFile, TorrentMeta};
use crate::util::atomic::write_bytes;
use crate::util::hash::Fingerprint;

#[derive(Debug, Clone)]
pub struct SwarmContext {
    pub repo: String,
    pub meta: TorrentMeta,
    pub magnet: Magnet,
    /// The listing's sha256 per path; None for the cached index, which has none (the plan's own
    /// fingerprint is then checked after the download).
    pub shas: Option<BTreeMap<String, String>>,
    /// The commit the listing was built from.
    pub revision: Option<String>,
    /// BEP 19 bases on allowed hosts only.
    pub web_seeds: Vec<String>,
    /// How many seeders the site counts; None when it did not say (or the cached index stood in).
    pub seeders: Option<i64>,
}

impl SwarmContext {
    /// The torrent's entry for a planned file, when the swarm can be expected to hold the same bytes:
    /// same size, and the listing's sha256 (or commit, for git-sha1 files) agrees with the plan.
    pub fn file_for(&self, planned: &PlannedFile, commit: &str) -> Option<&TorrentFile> {
        let f = self.meta.file(&planned.path)?;
        if planned.size.is_some_and(|s| s != f.size) {
            return None;
        }
        match (&planned.fingerprint, &self.shas) {
            (Some(Fingerprint::Sha256(want)), Some(shas)) => {
                (shas.get(&planned.path) == Some(want)).then_some(f)
            }
            (Some(Fingerprint::Sha256(_)), None) => Some(f),
            (Some(Fingerprint::GitSha1(_)), _) => {
                (self.revision.as_deref() == Some(commit)).then_some(f)
            }
            (None, None) => Some(f),
            (None, Some(_)) => None,
        }
    }
}

/// Only the site's own origin (or https://pirateface.co) may be a web seed: a listing must not
/// point us at other servers, ports, userinfo, or plaintext HTTP on pirateface.co.
pub(crate) fn allowed_seed(url: &str, config: &Config) -> bool {
    let Ok(u) = url::Url::parse(url) else {
        return false;
    };
    if !u.username().is_empty() || u.password().is_some() {
        return false;
    }
    let is_pf = u.scheme() == "https"
        && u.host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("pirateface.co"))
        && u.port_or_known_default() == Some(443);
    let matches_api = url::Url::parse(&config.api)
        .ok()
        .is_some_and(|api| matches!(api.scheme(), "http" | "https") && same_origin(&u, &api));
    is_pf || matches_api
}

async fn torrent_for(
    config: &Config,
    site: &SiteClient,
    path: &str,
    v1: &str,
) -> Result<Option<Vec<u8>>> {
    let cached = config.torrents_dir().join(format!("{v1}.torrent"));
    if let Ok(data) = std::fs::read(&cached) {
        if TorrentMeta::parse(&data).is_ok_and(|m| m.info_hash_v1 == v1) {
            return Ok(Some(data));
        }
        let _ = std::fs::remove_file(&cached); // a crash or a stale build left it: never the copy we want
    }
    let Some(data) = site.torrent_bytes(path).await? else {
        return Ok(None);
    };
    if TorrentMeta::parse(&data).is_ok_and(|m| m.info_hash_v1 == v1) {
        let _ = write_bytes(&cached, &data, None);
    }
    Ok(Some(data))
}

/// Ask the site about the plan's repo and build the swarm context. Ok(None) means "no swarm for this
/// repo", the reason reported as a Note. Err means the site could not answer (the cached index may).
pub async fn build(
    config: &Config,
    site: &SiteClient,
    plan: &Plan,
    events: &EventSink,
) -> Result<Option<SwarmContext>> {
    build_inner(config, site, plan, events, None).await
}

/// `build`, and when the site's .torrent is missing or cannot be used, the file list comes from peers
/// through the magnet, as the Python client's libtorrent session does: the repo stays on the swarm.
pub(crate) async fn build_with_peers(dl: &Downloader, plan: &Plan) -> Result<Option<SwarmContext>> {
    build_inner(&dl.config, &dl.site, plan, &dl.events, Some(dl)).await
}

async fn build_inner(
    config: &Config,
    site: &SiteClient,
    plan: &Plan,
    events: &EventSink,
    peers: Option<&Downloader>,
) -> Result<Option<SwarmContext>> {
    let entry = match site.lookup(&plan.repo, None).await {
        Ok(SiteAnswer::Found(e)) => e,
        Ok(SiteAnswer::NotListed) => {
            let rescued = !config.no_rescue;
            if rescued {
                site.rescue(&plan.repo).await;
            }
            let tail = if rescued {
                "; asked Pirate Face to add it"
            } else {
                ""
            };
            events(Event::Note(format!(
                "{} is not on Pirate Face{tail}",
                plan.repo
            )));
            return Ok(None);
        }
        Ok(SiteAnswer::LicenseRequired) => {
            events(Event::Note(format!(
                "{}: accept the license terms at {}/{}",
                plan.repo, config.api, plan.repo
            )));
            return Ok(None);
        }
        Ok(SiteAnswer::Unusable) => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(from_entry(config, site, plan, events, &entry, peers).await)
}

/// The site's .torrent for `v1`, parsed and checked against it.
async fn site_meta(
    config: &Config,
    site: &SiteClient,
    entry: &Entry,
    v1: &str,
) -> Result<TorrentMeta> {
    let path = entry
        .torrent
        .as_deref()
        .ok_or_else(|| Error::NotFound("the listing names no .torrent".into()))?;
    let data = torrent_for(config, site, path, v1)
        .await?
        .ok_or_else(|| Error::NotFound("the site has no .torrent for it".into()))?;
    let meta = TorrentMeta::parse(&data)?;
    if meta.info_hash_v1 != v1 {
        return Err(Error::Unavailable(
            "the .torrent is for another infohash".into(),
        ));
    }
    Ok(meta)
}

/// The file list from peers (BEP 9), checked like the site's: None when there is no swarm to ask or no
/// peer sent it in time.
#[cfg(feature = "torrent")]
async fn peer_meta(
    peers: Option<&Downloader>,
    plan: &Plan,
    events: &EventSink,
    magnet: &Magnet,
    why: &Error,
) -> Option<TorrentMeta> {
    let dl = peers.filter(|d| d.config.use_swarm)?;
    events(Event::Note(format!(
        "{}: Pirate Face's .torrent could not be used ({why}); asking peers for the file list",
        plan.repo
    )));
    match crate::index::mirror::meta_for(dl, magnet).await {
        Ok(m) => Some(m),
        Err(e) => {
            events(Event::Note(format!(
                "{}: no file list from peers: {e}",
                plan.repo
            )));
            None
        }
    }
}

#[cfg(not(feature = "torrent"))]
async fn peer_meta(
    _: Option<&Downloader>,
    _: &Plan,
    _: &EventSink,
    _: &Magnet,
    _: &Error,
) -> Option<TorrentMeta> {
    None
}

async fn from_entry(
    config: &Config,
    site: &SiteClient,
    plan: &Plan,
    events: &EventSink,
    entry: &Entry,
    peers: Option<&Downloader>,
) -> Option<SwarmContext> {
    let magnet = Magnet::parse(entry.magnet.as_deref()?).ok()?;
    let v1 = magnet.v1.clone()?;
    let meta = match plan.listing.as_ref().filter(|l| l.meta.info_hash_v1 == v1) {
        Some(l) => l.meta.clone(),
        None => match site_meta(config, site, entry, &v1).await {
            Ok(m) => m,
            // A listing this client won't write is refused, never retried through peers.
            Err(e @ Error::Unsafe(_)) => {
                events(Event::Note(format!("{}: {e}", plan.repo)));
                return None;
            }
            Err(why) => peer_meta(peers, plan, events, &magnet, &why).await?,
        },
    };
    let mut web_seeds: Vec<String> = magnet
        .web_seeds
        .iter()
        .chain(meta.url_list.iter())
        .filter(|u| allowed_seed(u, config))
        .cloned()
        .collect();
    web_seeds.dedup();
    let shas = Some(
        entry
            .files
            .iter()
            .map(|f| (f.path.clone(), f.sha256.to_ascii_lowercase()))
            .collect(),
    );
    Some(SwarmContext {
        repo: plan.repo.clone(),
        meta,
        magnet,
        shas,
        revision: entry.revision.clone(),
        web_seeds,
        seeders: entry.seeders,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_seed_allowlist() {
        let mut c = Config::from_env().unwrap();
        c.api = "https://pirateface.co".into();
        assert!(allowed_seed("https://pirateface.co/api/ws/a/b/c/", &c));
        assert!(!allowed_seed("https://evil.example/api/ws/", &c));
        assert!(!allowed_seed("http://pirateface.co/api/ws/", &c));
        c.api = "http://127.0.0.1:8080".into();
        assert!(allowed_seed("http://127.0.0.1:8080/ws/", &c));
    }
}
