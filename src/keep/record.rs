//! The stored value: compact JSON with up to 4 torrent entries, at most 1000 bytes bencoded.

use std::cmp::Reverse;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::dht::item::MAX_VALUE;
use crate::error::{Error, Result};
use crate::torrent::TorrentMeta;
use crate::torrent::meta::quote_path;

const MAX_ENTRIES: usize = 4;
/// Longest --note, in characters; readers drop an entry with a longer one.
pub const MAX_NOTE: usize = 80;
/// Longest torrent name kept, in characters.
pub const MAX_NAME: usize = 255;

/// One torrent in the pointer. Field order is the stored JSON's key order (the Python client's).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Entry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ih: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ih2: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sz: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub f: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Serialize)]
struct Stored<'a> {
    v: u8,
    repo: &'a str,
    t: &'a [Entry],
}

/// The value bytes: {"v":1,"repo":...,"t":[...]}, no spaces, non-ASCII kept as UTF-8.
pub fn encode(repo: &str, entries: &[Entry]) -> Vec<u8> {
    serde_json::to_vec(&Stored {
        v: 1,
        repo,
        t: entries,
    })
    .unwrap_or_default()
}

fn hex_of(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A string field: absent is fine, present must be a string.
fn text(raw: &Map<String, Value>, k: &str) -> std::result::Result<Option<String>, ()> {
    match raw.get(k) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(()),
    }
}

/// A count field: absent is fine, present must be a non-negative integer (not a bool or a float).
fn count(raw: &Map<String, Value>, k: &str) -> std::result::Result<Option<u64>, ()> {
    match raw.get(k) {
        None => Ok(None),
        Some(Value::Number(n)) => n.as_u64().map(Some).ok_or(()),
        Some(_) => Err(()),
    }
}

/// A stored entry with only the known fields, or None if it is malformed.
fn entry(raw: &Value) -> Option<Entry> {
    let raw = raw.as_object()?;
    if !raw.contains_key("ih") && !raw.contains_key("ih2") {
        return None;
    }
    let e = Entry {
        ih: text(raw, "ih").ok()?,
        ih2: text(raw, "ih2").ok()?,
        n: text(raw, "n").ok()?,
        sz: count(raw, "sz").ok()?,
        f: count(raw, "f").ok()?,
        at: count(raw, "at").ok()?,
        note: text(raw, "note").ok()?,
    };
    // An empty infohash is allowed (the Python reader only checks non-empty ones).
    let ok =
        e.ih.as_deref()
            .is_none_or(|h| h.is_empty() || hex_of(h, 40))
            && e.ih2
                .as_deref()
                .is_none_or(|h| h.is_empty() || hex_of(h, 64))
            && e.n.as_deref().is_none_or(|n| n.chars().count() <= MAX_NAME)
            && e.note
                .as_deref()
                .is_none_or(|n| n.chars().count() <= MAX_NOTE);
    ok.then_some(e)
}

/// Python's `value.get("v") == 1`: 1, 1.0 and true all compare equal to 1 there.
fn is_one(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Number(n)) => n.as_f64() == Some(1.0),
        Some(Value::Bool(b)) => *b,
        _ => false,
    }
}

/// The valid entries of a stored value for repo; a malformed value has none.
pub fn entries(item: &[u8], repo: &str) -> Vec<Entry> {
    let Ok(Value::Object(value)) = serde_json::from_slice::<Value>(item) else {
        return Vec::new();
    };
    if !is_one(value.get("v")) || value.get("repo").and_then(Value::as_str) != Some(repo) {
        return Vec::new();
    }
    match value.get("t") {
        Some(Value::Array(found)) => found.iter().filter_map(entry).collect(),
        _ => Vec::new(),
    }
}

fn same(a: &Entry, b: &Entry) -> bool {
    let eq = |x: &Option<String>, y: &Option<String>| {
        x.as_deref().is_some_and(|h| !h.is_empty() && x == y)
    };
    eq(&a.ih, &b.ih) || eq(&a.ih2, &b.ih2)
}

/// Bencoded length of a byte-string value: "<len>:<bytes>".
fn bencoded_len(value: &[u8]) -> usize {
    value.len().to_string().len() + 1 + value.len()
}

/// The value to put: entry first, then the newest other entries that still fit in 1000 bytes, 4 at most.
pub fn merge(item: &[u8], repo: &str, entry: &Entry) -> Result<Vec<u8>> {
    let mut others: Vec<Entry> = entries(item, repo)
        .into_iter()
        .filter(|e| !same(e, entry))
        .collect();
    others.sort_by_key(|e| Reverse(e.at.unwrap_or(0)));
    let mut kept: Vec<Entry> = Vec::new();
    for e in std::iter::once(entry.clone()).chain(others) {
        if kept.len() >= MAX_ENTRIES {
            continue;
        }
        kept.push(e);
        if bencoded_len(&encode(repo, &kept)) > MAX_VALUE {
            kept.pop();
        }
    }
    if kept.is_empty() {
        return Err(Error::Invalid(
            "this torrent's entry alone is over the 1000 bytes a DHT item can hold".into(),
        ));
    }
    Ok(encode(repo, &kept))
}

/// The entry for a parsed torrent: its infohashes, name, total size and file count (pad files left out).
pub fn from_meta(meta: &TorrentMeta) -> Entry {
    Entry {
        ih: Some(meta.info_hash_v1.clone()),
        ih2: meta.info_hash_v2.clone(),
        n: Some(meta.name.clone()),
        sz: Some(meta.total_size()),
        f: Some(meta.files.len() as u64),
        ..Entry::default()
    }
}

/// The magnet for an entry: its infohashes and name, nothing else.
pub fn magnet_of(e: &Entry) -> String {
    let mut params = Vec::new();
    if let Some(ih) = e.ih.as_deref().filter(|h| !h.is_empty()) {
        params.push(format!("xt=urn:btih:{ih}"));
    }
    if let Some(ih2) = e.ih2.as_deref().filter(|h| !h.is_empty()) {
        params.push(format!("xt=urn:btmh:1220{ih2}"));
    }
    if let Some(n) = e.n.as_deref().filter(|n| !n.is_empty()) {
        params.push(format!("dn={}", quote_path(n)));
    }
    format!("magnet:?{}", params.join("&"))
}
