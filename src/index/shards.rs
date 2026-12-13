//! Parsing of cached magnet-index shards: magnet -> Entry, with build order and removals applied.
//!
//! A shard is untrusted input that arrives over the network and then decides where the engine connects,
//! so every line is validated and the magnet is rebuilt from the validated parts only.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;

use crate::api::TRACKERS;
use crate::torrent::magnet::{btih_hex, query_pairs};
use crate::util::patterns::{is_hex, is_repo};

/// urllib.parse.quote(safe=""): everything but unreserved characters is escaped.
pub(crate) const QUOTE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

static SHARD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d{4}-\d{2}-\d{2})\.txt$").expect("static regex"));
static REMOVED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^removed-(\d{4}-\d{2}-\d{2})\.txt$").expect("static regex"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub magnet: String,
    pub infohash: String,
    /// The shard date this magnet was last written in.
    pub build: String,
    /// From the web seed's path, when it names a full lowercase commit.
    pub commit: Option<String>,
}

/// Every repo the cached index lists, with removals applied.
#[derive(Debug, Clone, Default)]
pub struct Parsed {
    pub entries: BTreeMap<String, Entry>,
    /// A removals list could not be read: this copy answers nothing until a sync replaces it.
    pub broken: bool,
    /// The newest build date on disk.
    pub build: Option<String>,
}

impl Parsed {
    pub fn resolve(&self, repo: &str) -> Option<&Entry> {
        self.entries.get(repo)
    }
}

/// The date a shard or removals file name carries, and whether it is a removals file.
pub fn shard_date(name: &str) -> Option<(String, bool)> {
    if let Some(c) = SHARD.captures(name) {
        return Some((c[1].to_owned(), false));
    }
    REMOVED.captures(name).map(|c| (c[1].to_owned(), true))
}

/// (repo id, commit, ws url) from a magnet's single web seed, or None when it cannot be trusted:
/// another host, a second ws=, a path that is not /api/ws/owner/name, or a name that is not a repo id.
pub fn web_seed_from(
    pairs: &[(String, String)],
    hosts: &BTreeSet<String>,
) -> Option<(String, Option<String>, String)> {
    let ws: Vec<&String> = pairs
        .iter()
        .filter(|(k, _)| k == "ws")
        .map(|(_, v)| v)
        .collect();
    let [ws] = ws.as_slice() else {
        return None; // engines honour every ws=; a second one would be an unchecked server
    };
    let url = url::Url::parse(ws).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !hosts.contains(url.host_str()?) {
        return None;
    }
    let parts: Vec<&str> = url.path().split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 4 || parts[0] != "api" || parts[1] != "ws" {
        return None;
    }
    let repo = format!("{}/{}", parts[2], parts[3]);
    let commit = parts
        .get(4)
        .filter(|c| is_hex(c, 40) && c.bytes().all(|b| !b.is_ascii_uppercase()))
        .map(|c| c.to_string());
    is_repo(&repo).then(|| (repo, commit, ws.to_string()))
}

/// The v1 infohash (hex or base32 btih) as lowercase hex.
pub fn infohash_from(pairs: &[(String, String)]) -> Option<String> {
    pairs
        .iter()
        .filter(|(k, _)| k == "xt")
        .find_map(|(_, v)| v.strip_prefix("urn:btih:").and_then(btih_hex))
}

pub fn infohash_of(magnet: &str) -> Option<String> {
    let query = magnet.split_once('?')?.1;
    infohash_from(&query_pairs(query))
}

/// A magnet built only from what was validated: the v1 hash, a well-formed v2 hash, one web seed and the
/// site's own trackers. A shard's trackers are never carried: they would learn the user's IP and infohash.
pub fn magnet_for(infohash: &str, pairs: &[(String, String)], ws_url: &str) -> String {
    let mut parts = vec![format!("xt=urn:btih:{infohash}")];
    let v2 = pairs
        .iter()
        .filter(|(k, _)| k == "xt")
        .filter_map(|(_, v)| v.strip_prefix("urn:btmh:"))
        .find(|d| d.len() == 68 && d.starts_with("1220") && is_hex(d, 68));
    if let Some(d) = v2 {
        parts.push(format!("xt=urn:btmh:{}", d.to_ascii_lowercase()));
    }
    parts.push(format!("ws={}", utf8_percent_encode(ws_url, QUOTE)));
    for t in TRACKERS {
        parts.push(format!("tr={}", utf8_percent_encode(t, QUOTE)));
    }
    format!("magnet:?{}", parts.join("&"))
}

/// A file's lines: empty when missing, None when it exists but cannot be read (never read as empty:
/// that would apply a build without its removals).
fn lines(path: &Path) -> Option<Vec<String>> {
    match std::fs::read(path) {
        Ok(data) => Some(
            String::from_utf8_lossy(&data)
                .lines()
                .map(str::to_owned)
                .collect(),
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
        Err(_) => None,
    }
}

/// The infohashes a removals file names, or None when any non-blank line is not exactly 40 hex:
/// searching lines for a hex run would shift the window and quietly miss a removal.
fn removed_hashes(path: &Path) -> Option<HashSet<String>> {
    let mut found = HashSet::new();
    for line in lines(path)? {
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        if !is_hex(text, 40) {
            return None;
        }
        found.insert(text.to_ascii_lowercase());
    }
    Some(found)
}

/// Every build date on disk, oldest first. Removals-only builds count: they are exactly the builds
/// that drop models.
pub fn dates(dir: &Path) -> Vec<String> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let found: BTreeSet<String> = read
        .flatten()
        .filter_map(|e| shard_date(&e.file_name().to_string_lossy()).map(|(d, _)| d))
        .collect();
    found.into_iter().collect()
}

/// Walk every build in date order, applying each date's removals right after its shard, so a model
/// dropped and re-added later stays listed. Within one shard the last line wins.
pub fn parse(dir: &Path, hosts: &BTreeSet<String>) -> Parsed {
    let all = dates(dir);
    let mut found: BTreeMap<String, Entry> = BTreeMap::new();
    for date in &all {
        let Some(gone) = removed_hashes(&dir.join(format!("removed-{date}.txt"))) else {
            return Parsed {
                broken: true,
                build: all.last().cloned(),
                ..Parsed::default()
            };
        };
        // An unreadable shard only costs that build's additions (the safe direction).
        for line in lines(&dir.join(format!("{date}.txt"))).unwrap_or_default() {
            let magnet = line.trim();
            let Some((_, query)) = magnet.split_once('?') else {
                continue;
            };
            let pairs = query_pairs(query);
            let Some((repo, commit, ws)) = web_seed_from(&pairs, hosts) else {
                continue;
            };
            let Some(infohash) = infohash_from(&pairs) else {
                continue;
            };
            let magnet = magnet_for(&infohash, &pairs, &ws);
            let build = date.clone();
            found.insert(
                repo,
                Entry {
                    magnet,
                    infohash,
                    build,
                    commit,
                },
            );
        }
        found.retain(|_, e| !gone.contains(&e.infohash));
    }
    Parsed {
        entries: found,
        broken: false,
        build: all.last().cloned(),
    }
}
