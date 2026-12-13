//! A torrent as a client lists it, normalised across qBittorrent and spill.

use serde_json::Value;

/// A torrent as a client lists it, normalised across clients.
#[derive(Debug, Clone, Default)]
pub struct Entry {
    /// The client's own id (qBittorrent: v1, or v2 cut to 40 digits; spill: its stable id).
    pub hash: String,
    pub infohash_v1: String,
    pub infohash_v2: String,
    pub name: String,
    pub save_path: String,
    pub state: String,
    pub progress: f64,
    pub amount_left: u64,
    pub last_error: Option<String>,
}

impl Entry {
    pub(super) fn from_qbt(t: &Value) -> Self {
        let s = |k: &str| t[k].as_str().unwrap_or_default().to_owned();
        Entry {
            hash: s("hash"),
            infohash_v1: s("infohash_v1"),
            infohash_v2: s("infohash_v2"),
            name: s("name"),
            save_path: s("save_path"),
            state: s("state"),
            progress: t["progress"].as_f64().unwrap_or(0.0),
            amount_left: t["amount_left"].as_u64().unwrap_or(u64::MAX),
            last_error: None,
        }
    }

    #[cfg(unix)]
    pub(super) fn from_spill(r: &Value) -> Self {
        let n = |k: &str| r[k].as_u64().unwrap_or(0);
        let s = |k: &str| r[k].as_str().unwrap_or_default().to_owned();
        let done = r["completed"].as_bool() == Some(true);
        let total = n("total_bytes");
        let progress = if done {
            1.0
        } else if total > 0 {
            (n("verified_bytes") as f64 / total as f64).min(0.9999)
        } else {
            0.0
        };
        Entry {
            hash: s("id"),
            infohash_v1: s("v1"),
            infohash_v2: s("v2"),
            name: s("name"),
            save_path: s("output_dir"),
            state: s("state"),
            progress,
            amount_left: if done {
                0
            } else {
                n("wanted_bytes").saturating_sub(n("wanted_verified_bytes"))
            },
            last_error: r["last_error"].as_str().map(str::to_owned),
        }
    }

    pub(super) fn ids(&self) -> [&str; 3] {
        [&self.hash, &self.infohash_v1, &self.infohash_v2]
    }
}

/// The entry matching any of these infohashes or ids (case-insensitive).
pub fn find(entries: Vec<Entry>, wanted: &[&str]) -> Option<Entry> {
    let wanted: Vec<String> = wanted.iter().map(|w| w.to_lowercase()).collect();
    entries.into_iter().find(|e| {
        e.ids()
            .iter()
            .any(|id| !id.is_empty() && wanted.contains(&id.to_lowercase()))
    })
}
