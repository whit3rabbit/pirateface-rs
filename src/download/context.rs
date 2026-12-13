//! What the swarm knows about a repo: the site's entry, its .torrent (cached by v1 infohash) and the
//! web seeds this client is willing to contact.

use std::collections::BTreeMap;

use super::events::{Event, EventSink};
use super::plan::{Plan, PlannedFile};
use crate::api::{Entry, SiteAnswer, SiteClient};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::net::host_of;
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
            (None, _) => Some(f),
        }
    }
}

/// Only the site's own host (or PF_API's) may be a web seed: a listing must not point us at other servers.
pub(crate) fn allowed_seed(url: &str, config: &Config) -> bool {
    let ok_scheme = url.starts_with("https://")
        || (url.starts_with("http://") && config.api.starts_with("http://"));
    let host = host_of(url);
    ok_scheme
        && host.is_some()
        && (host.as_deref() == Some("pirateface.co") || host == config.api_host())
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
    Ok(from_entry(config, site, plan, events, &entry).await)
}

async fn from_entry(
    config: &Config,
    site: &SiteClient,
    plan: &Plan,
    events: &EventSink,
    entry: &Entry,
) -> Option<SwarmContext> {
    let magnet = Magnet::parse(entry.magnet.as_deref()?).ok()?;
    let v1 = magnet.v1.clone()?;
    let meta = match plan.listing.as_ref().filter(|l| l.meta.info_hash_v1 == v1) {
        Some(l) => l.meta.clone(),
        None => {
            let data = match torrent_for(config, site, entry.torrent.as_deref()?, &v1).await {
                Ok(Some(d)) => d,
                _ => return None,
            };
            match TorrentMeta::parse(&data) {
                Ok(m) if m.info_hash_v1 == v1 => m,
                Ok(_) => return None,
                Err(e @ Error::Unsafe(_)) => {
                    events(Event::Note(format!("{}: {e}", plan.repo)));
                    return None;
                }
                Err(_) => return None,
            }
        }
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
