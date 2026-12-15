//! Parsing of cached magnet-index shards: magnet -> Entry, with build order and removals applied.
//!
//! A shard is untrusted input that arrives over the network and then decides where the engine connects,
//! so every line is validated and the magnet is rebuilt from the validated parts only.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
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
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?;
    if !hosts.contains(host) {
        return None;
    }
    let scheme_ok = if host.eq_ignore_ascii_case("pirateface.co") {
        url.scheme() == "https" && url.port_or_known_default() == Some(443)
    } else {
        url.scheme() == "https"
            || (url.scheme() == "http"
                && matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]"))
    };
    if !scheme_ok {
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

const MAX_SHARD_BYTES: u64 = 256 << 20;

/// A file's bytes: empty when missing, None when it exists but cannot be read or exceeds the cap
/// (never read as empty: that would apply a build without its removals).
fn read(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    let mut data = Vec::new();
    file.take(MAX_SHARD_BYTES + 1).read_to_end(&mut data).ok()?;
    (data.len() as u64 <= MAX_SHARD_BYTES).then_some(data)
}

/// A shard's bytes into `buf`, left empty when it is missing, cannot be read, or exceeds the cap.
/// One buffer serves every shard: a fresh one each kept the freed ones resident (macOS), a shard's
/// size per build.
fn read_into(path: &Path, buf: &mut Vec<u8>) {
    use std::io::Read;
    buf.clear();
    let whole =
        std::fs::File::open(path).and_then(|f| f.take(MAX_SHARD_BYTES + 1).read_to_end(buf));
    if whole.is_err() || buf.len() as u64 > MAX_SHARD_BYTES {
        buf.clear(); // never half a shard: "the last line wins" needs all of it
    }
}

/// A v1 infohash as bytes: a third of the hex string, and no allocation per model.
type Hash = [u8; 20];

fn hash_bytes(hex40: &str) -> Option<Hash> {
    let mut out = [0u8; 20];
    hex::decode_to_slice(hex40, &mut out).ok()?;
    Some(out)
}

/// The infohashes a removals file names, or None when any non-blank line is not exactly 40 hex:
/// searching lines for a hex run would shift the window and quietly miss a removal.
fn removed_hashes(path: &Path) -> Option<HashSet<Hash>> {
    let data = read(path)?;
    let mut found = HashSet::new();
    for line in String::from_utf8_lossy(&data).lines() {
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        if !is_hex(text, 40) {
            return None;
        }
        found.insert(hash_bytes(text)?);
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

/// Whether any `ws=` value of `query`, decoded as `query_pairs` decodes it, contains `name`. A cheap
/// necessary condition for `web_seed_from` to name a repo called `name`: the URL parser keeps path
/// characters as they are, except that it drops tabs and newlines, so those are dropped here too.
fn ws_mentions(query: &str, name: &str) -> bool {
    // Fast reject without decoding: the name is not there literally, and no escape could spell part of
    // it or a dropped tab or newline (shards escape only ':' and '/' in practice).
    if !query.contains(name) && !may_hide_name(query) {
        return false;
    }
    let decode = |v: &str| {
        percent_decode_str(&v.replace('+', " "))
            .decode_utf8_lossy()
            .into_owned()
    };
    query.split('&').any(|p| {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        if decode(k) != "ws" {
            return false;
        }
        let v = decode(v);
        if v.contains(['\t', '\n', '\r']) {
            v.replace(['\t', '\n', '\r'], "").contains(name)
        } else {
            v.contains(name)
        }
    })
}

/// Whether `query` has a %XX escape of a character a repo name or a URL-dropped tab/newline could use.
fn may_hide_name(query: &str) -> bool {
    let b = query.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16);
    b.iter().enumerate().any(|(i, &c)| {
        c == b'%'
            && match (
                b.get(i + 1).and_then(|&h| hex(h)),
                b.get(i + 2).and_then(|&l| hex(l)),
            ) {
                (Some(h), Some(l)) => {
                    let d = (h * 16 + l) as u8;
                    d.is_ascii_alphanumeric()
                        || matches!(d, b'-' | b'.' | b'_' | b'~' | b'\t' | b'\n' | b'\r')
                        || d >= 0x80
                }
                _ => false,
            }
    })
}

/// One validated shard line, before anything is kept from it.
struct Line<'a> {
    date: &'a str,
    infohash: String,
    commit: Option<String>,
    pairs: &'a [(String, String)],
    ws: &'a str,
}

struct Walked<V> {
    found: BTreeMap<String, (Hash, V)>,
    broken: bool,
    build: Option<String>,
}

/// Walk every build in date order, applying each date's removals right after its shard, so a model
/// dropped and re-added later stays listed. Within one shard the last line wins. Only repos `want`
/// names are kept, as whatever `make` builds: a full Entry is about 0.5 KB, so the callers that need
/// a count or one repo keep far less (the full map of a 140k-model index is over 100 MB).
/// `hint`: a repo's name part when only that repo is wanted; lines whose web seed does not mention it
/// skip the full parse (most of the cost on a 100k-line index).
fn walk<V>(
    dir: &Path,
    hosts: &BTreeSet<String>,
    hint: Option<&str>,
    want: impl Fn(&str) -> bool,
    make: impl Fn(Line<'_>) -> V,
) -> Walked<V> {
    let all = dates(dir);
    let build = all.last().cloned();
    let mut found: BTreeMap<String, (Hash, V)> = BTreeMap::new();
    let mut data = Vec::new();
    for date in &all {
        let Some(gone) = removed_hashes(&dir.join(format!("removed-{date}.txt"))) else {
            return Walked {
                found: BTreeMap::new(),
                broken: true,
                build,
            };
        };
        // An unreadable shard only costs that build's additions (the safe direction).
        read_into(&dir.join(format!("{date}.txt")), &mut data);
        for line in String::from_utf8_lossy(&data).lines() {
            let Some((_, query)) = line.trim().split_once('?') else {
                continue;
            };
            if hint.is_some_and(|name| !ws_mentions(query, name)) {
                continue;
            }
            let pairs = query_pairs(query);
            let Some((repo, commit, ws)) = web_seed_from(&pairs, hosts) else {
                continue;
            };
            if !want(&repo) {
                continue;
            }
            let Some(infohash) = infohash_from(&pairs) else {
                continue;
            };
            let Some(hash) = hash_bytes(&infohash) else {
                continue;
            };
            let line = Line {
                date,
                infohash,
                commit,
                pairs: &pairs,
                ws: &ws,
            };
            found.insert(repo, (hash, make(line)));
        }
        found.retain(|_, (hash, _)| !gone.contains(hash));
    }
    Walked {
        found,
        broken: false,
        build,
    }
}

fn entry(line: Line<'_>) -> Entry {
    Entry {
        magnet: magnet_for(&line.infohash, line.pairs, line.ws),
        build: line.date.to_owned(),
        infohash: line.infohash,
        commit: line.commit,
    }
}

fn parsed(walked: Walked<Entry>) -> Parsed {
    Parsed {
        entries: walked.found.into_iter().map(|(k, (_, e))| (k, e)).collect(),
        broken: walked.broken,
        build: walked.build,
    }
}

/// Every repo the cached copy lists. Costs about 0.7 KB of memory per model: use `lookup` for one
/// repo and `summary` for a count.
pub fn parse(dir: &Path, hosts: &BTreeSet<String>) -> Parsed {
    parsed(walk(dir, hosts, None, |_| true, entry))
}

/// `parse`, keeping only `repo`: the same answer for it, without holding every other model.
pub fn lookup(dir: &Path, hosts: &BTreeSet<String>, repo: &str) -> Parsed {
    let name = repo.rsplit('/').next().unwrap_or(repo);
    parsed(walk(dir, hosts, Some(name), |r| r == repo, entry))
}

/// How many models the cached copy lists, without building their magnets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    pub models: usize,
    /// As `Parsed::broken`.
    pub broken: bool,
    /// The newest build date on disk.
    pub build: Option<String>,
}

pub fn summary(dir: &Path, hosts: &BTreeSet<String>) -> Summary {
    let walked = walk(dir, hosts, None, |_| true, |_| ());
    Summary {
        models: walked.found.len(),
        broken: walked.broken,
        build: walked.build,
    }
}
