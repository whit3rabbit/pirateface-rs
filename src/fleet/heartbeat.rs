//! The Smart Seeding heartbeat: `POST /api/smart-seed/heartbeat` while `pf smart-seed` runs, telling the
//! site what the node holds. It beats on start, after every plan rotation, and every five minutes.
//! Failures are silent by design: the beat informs the site; it never delays, blocks or stops seeding.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use reqwest::Client;
use serde_json::{Value, json};

use super::store::HeldFile;

/// One beat every five minutes while Smart Seeding runs.
pub const INTERVAL: Duration = Duration::from_secs(5 * 60);
/// A beat is fire-and-forget: a slow endpoint is skipped, never waited on.
const TIMEOUT: Duration = Duration::from_secs(10);
/// The most active Smart Seeding torrents (and file roots) one beat reports.
pub const MAX_ACTIVE: usize = 500;

/// (infohash, path) of a file, as the plan and the manifest name it.
pub type Key = (String, String);

/// A selected file the current plan names that is still downloading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub path: String,
    pub file_root: String,
    pub infohash: String,
}

/// What the engine sees right now: per-file (upload, download) bytes/s, per-file progress in [0, 1],
/// the aggregate download rate, and the plan's files still downloading.
#[derive(Debug, Clone, Default)]
pub struct Live {
    pub rates: HashMap<Key, (u64, u64)>,
    pub progress: HashMap<Key, f64>,
    pub download_bps: u64,
    pub pending: Vec<Pending>,
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn root_of(file_root: &str, infohash: &str) -> String {
    let r = if file_root.is_empty() {
        infohash
    } else {
        file_root
    };
    r.trim().to_lowercase()
}

/// Accepts 40-hex v1 roots and 64-hex roots (the site matches both).
fn is_root(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && is_lower_hex(s)
}

fn active_file_roots(entries: &[HeldFile]) -> Vec<String> {
    let mut seen = HashSet::new();
    entries
        .iter()
        .map(|e| root_of(&e.file_root, &e.infohash))
        .filter(|r| is_root(r) && seen.insert(r.clone()))
        .take(MAX_ACTIVE)
        .collect()
}

fn active_infohashes(entries: &[HeldFile]) -> Vec<String> {
    let mut seen = HashSet::new();
    entries
        .iter()
        .map(|e| e.infohash.trim().to_lowercase())
        .filter(|h| h.len() == 40 && is_lower_hex(h) && seen.insert(h.clone()))
        .take(MAX_ACTIVE)
        .collect()
}

/// The `file_rates` list: the held entries first (default progress 1.0), then the pending plan files
/// (default 0.0), deduplicated by (infohash, path) and by file root, held winning.
fn file_rates(entries: &[HeldFile], live: &Live) -> Vec<Value> {
    let mut seen_keys = HashSet::new();
    let mut seen_roots = HashSet::new();
    let mut out = Vec::new();
    let items = entries
        .iter()
        .map(|e| (&e.path, &e.file_root, &e.infohash, 1.0))
        .chain(
            live.pending
                .iter()
                .map(|p| (&p.path, &p.file_root, &p.infohash, 0.0)),
        );
    for (path, file_root, infohash, default) in items {
        let root = root_of(file_root, infohash);
        if !is_root(&root) {
            continue;
        }
        let key = (infohash.clone(), path.clone());
        if seen_keys.contains(&key) || seen_roots.contains(&root) {
            continue;
        }
        let (up, down) = live.rates.get(&key).copied().unwrap_or((0, 0));
        let p = live.progress.get(&key).copied().unwrap_or(default);
        out.push(json!({
            "file_root": root,
            "upload_bps": up,
            "download_bps": down,
            "progress": p.clamp(0.0, 1.0),
        }));
        seen_keys.insert(key);
        seen_roots.insert(root);
    }
    out
}

/// One beat's JSON body. `entries` must already be the complete (non-partial) held files.
pub fn payload(budget_bytes: u64, entries: &[HeldFile], live: &Live) -> Value {
    json!({
        "pledged_bytes": budget_bytes,
        "active_file_count": entries.len(),
        "active_infohashes": active_infohashes(entries),
        "active_file_roots": active_file_roots(entries),
        "download_bps": live.download_bps,
        "file_rates": file_rates(entries, live),
    })
}

/// Complete held files only: partials are not usable files yet and are never reported.
pub fn complete(entries: &[HeldFile]) -> Vec<HeldFile> {
    entries.iter().filter(|e| !e.partial).cloned().collect()
}

/// POST one beat, carrying the account key when one is saved (the key goes only to `api`, the
/// site). Never fails: an unreachable site or a refused beat is an outage of the beat, not of the node.
pub async fn send(http: &Client, api: &str, key: Option<&str>, body: &Value) {
    let mut req = http
        .post(format!("{api}/api/smart-seed/heartbeat"))
        .timeout(TIMEOUT)
        .json(body);
    if let Some(k) = key {
        req = req.bearer_auth(k);
    }
    if let Ok(resp) = req.send().await {
        // Drained only so the connection can be reused; bounded like every other site answer.
        let _ = crate::net::read_limited(resp, 64 << 10).await;
    }
}

/// One of a torrent's files as the snapshot lists it: its path, its size and the bytes done.
pub struct Listed {
    pub path: String,
    pub size: u64,
    pub done: u64,
}

/// Split one torrent's rates over its listed files: upload equally over every listed file, download
/// equally over the incomplete ones; the remainder lands on the first files, so the per-file sums
/// match the torrent's totals. Returns (path -> (up, down), path -> progress).
pub fn split(
    listed: &[Listed],
    up_total: u64,
    down_total: u64,
) -> (HashMap<String, (u64, u64)>, HashMap<String, f64>) {
    let mut rates = HashMap::new();
    let mut progress = HashMap::new();
    if listed.is_empty() {
        return (rates, progress);
    }
    let n = listed.len() as u64;
    let (base_up, extra_up) = (up_total / n, up_total % n);
    let mut incomplete = Vec::new();
    for f in listed {
        let p = if f.size == 0 {
            1.0
        } else {
            (f.done as f64 / f.size as f64).clamp(0.0, 1.0)
        };
        progress.insert(f.path.clone(), p);
        if p < 1.0 {
            incomplete.push(f.path.clone());
        }
    }
    let m = incomplete.len() as u64;
    let base_down = down_total.checked_div(m).unwrap_or(0);
    let extra_down = down_total.checked_rem(m).unwrap_or(0);
    let down: HashMap<&String, u64> = incomplete
        .iter()
        .enumerate()
        .map(|(j, p)| (p, base_down + u64::from((j as u64) < extra_down)))
        .collect();
    for (k, f) in listed.iter().enumerate() {
        let up = base_up + u64::from((k as u64) < extra_up);
        rates.insert(
            f.path.clone(),
            (up, down.get(&f.path).copied().unwrap_or(0)),
        );
    }
    (rates, progress)
}
