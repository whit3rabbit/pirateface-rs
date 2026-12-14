//! Pirate Face's magnet index: a weekly torrent of shards (one bare magnet per line) plus removals.
//! A cached copy in PF_CACHE/index/ answers lookups while pirateface.co cannot be reached, so a model
//! can still come from the swarm instead of only from Hugging Face.

#[cfg(feature = "torrent")]
pub mod mirror;
pub mod shards;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

pub use shards::{Entry, Parsed, Summary};

use crate::api::{SiteAnswer, SiteClient};
use crate::config::Config;

pub const INDEX_REPO: &str = "pirateface/magnet-index";
/// The torrent name of every build.
pub const NAME: &str = "magnet-index";

/// The 2026-11-09 build, for a copy that has never synced and a site that does not answer.
pub const BOOTSTRAP_MAGNET: &str = concat!(
    "magnet:?xt=urn:btih:5f47f5c8edd0ffde0142229bb1fbe111f33d773f",
    "&xt=urn:btmh:12207d3e6dfe08b37a6ea047fb9f4541b183fa95e18cd5660eb007f8ea47e4b4d663",
    "&tr=udp%3A%2F%2Ftracker.pirateface.co%3A6969%2Fannounce",
    "&tr=http%3A%2F%2Ftracker.pirateface.co%3A6969%2Fannounce"
);

static FILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:LICENSE|shards/(?:removed-)?\d{4}-\d{2}-\d{2}\.txt)$").expect("static regex")
});

/// Whether a path is one an index build may carry (the licence and shards, nothing else).
pub fn is_index_file(path: &str) -> bool {
    FILE.is_match(path)
}

pub fn dir(config: &Config) -> PathBuf {
    config.cache_dir.join("index")
}

pub fn shards_dir(config: &Config) -> PathBuf {
    dir(config).join("shards")
}

/// Hosts a shard's web seed may name: the site's own and the configured PF_API host (a mirror).
pub fn allowed_hosts(config: &Config) -> BTreeSet<String> {
    let mut hosts = BTreeSet::from(["pirateface.co".to_owned()]);
    hosts.extend(config.api_host());
    hosts
}

/// Read and parse the cached copy. Blocking: shards can be tens of MB, and the result holds every
/// model (over 100 MB for a full index). Prefer `load_one` or `summary` when they answer the question.
pub fn load(config: &Config) -> Parsed {
    shards::parse(&shards_dir(config), &allowed_hosts(config))
}

/// The cached copy's answer for one repo. Blocking.
pub fn load_one(config: &Config, repo: &str) -> Parsed {
    shards::lookup(&shards_dir(config), &allowed_hosts(config), repo)
}

/// How many models the cached copy lists. Blocking.
pub fn summary(config: &Config) -> Summary {
    shards::summary(&shards_dir(config), &allowed_hosts(config))
}

/// What the last sync recorded.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub build: Option<String>,
    #[serde(default)]
    pub magnet: Option<String>,
    #[serde(default)]
    pub shards: Vec<String>,
    /// sha256 per shard file name: a rewrite at the same size is caught on the next sync.
    #[serde(default)]
    pub digests: BTreeMap<String, String>,
    /// Unix seconds.
    #[serde(default)]
    pub synced: Option<f64>,
}

pub fn state_path(config: &Config) -> PathBuf {
    dir(config).join("state.json")
}

/// The recorded state, or the default when missing or unreadable.
pub fn state(config: &Config) -> State {
    std::fs::read(state_path(config))
        .ok()
        .and_then(|d| serde_json::from_slice(&d).ok())
        .unwrap_or_default()
}

/// The build the site says is current, as (magnet, v1 infohash), or None when it does not answer.
pub async fn published(site: &SiteClient) -> Option<(String, String)> {
    let Ok(SiteAnswer::Found(entry)) = site.lookup(INDEX_REPO, None).await else {
        return None;
    };
    let magnet = entry.magnet.clone()?;
    let v1 = entry
        .infohash
        .clone()
        .filter(|h| crate::util::patterns::is_hex(h, 40))
        .map(|h| h.to_ascii_lowercase())
        .or_else(|| shards::infohash_of(&magnet))?;
    Some((magnet, v1))
}
