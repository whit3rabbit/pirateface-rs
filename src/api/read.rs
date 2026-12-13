//! Read-only routes beyond the repo lookup.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;

use super::{FileRoot, FileRow, SiteClient, TRACKERS, TorrentStatus};
use crate::error::{Error, Result};
use crate::net::read_limited;

impl SiteClient {
    /// One file's own swarm by BEP 52 pieces root; None if not listed or unreachable.
    pub async fn file_root(&self, root: &str) -> Option<FileRoot> {
        if !root.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        serde_json::from_value(
            self.get_json(&format!("/api/files/{root}"), 15, None)
                .await?,
        )
        .ok()
    }

    /// Listed rows whose sha256 is one of `digests`, keyed by lowercased digest. At most 100 per request.
    /// An empty map is an answer: no listed model holds these files.
    pub async fn rows_by_sha256(
        &self,
        digests: &[String],
    ) -> Result<BTreeMap<String, Vec<FileRow>>> {
        let mut all: Vec<String> = digests.iter().map(|d| d.to_ascii_lowercase()).collect();
        all.sort();
        all.dedup();
        let mut rows = BTreeMap::new();
        for chunk in all.chunks(100) {
            let resp = self
                .http
                .post(format!("{}/api/files/by-sha256", self.base))
                .timeout(Duration::from_secs(30))
                .json(&serde_json::json!({ "hashes": chunk }))
                .send()
                .await
                .map_err(|e| Error::Unreachable(format!("{} ({e})", self.base)))?;
            let status = resp.status();
            if !status.is_success() {
                return Err(Error::Unreadable(format!(
                    "the site refused the lookup (HTTP {})",
                    status.as_u16()
                )));
            }
            let body: Value = serde_json::from_slice(&read_limited(resp, 16 << 20).await?)
                .map_err(|e| {
                    Error::Unreadable(format!("the site's answer could not be read ({e})"))
                })?;
            let map = body.as_object().ok_or_else(|| {
                Error::Unreadable("the site's answer was not a {hash: [rows]} map".into())
            })?;
            for digest in chunk {
                let listed: Vec<FileRow> = map
                    .get(digest)
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .ok_or_else(|| {
                        Error::Unreadable(format!(
                            "the site's answer was missing or malformed for {digest}"
                        ))
                    })?;
                if listed
                    .iter()
                    .any(|r| r.repo_id.is_empty() || r.path.is_empty())
                {
                    return Err(Error::Unreadable(format!(
                        "the site's answer was malformed for {digest}"
                    )));
                }
                rows.insert(digest.clone(), listed);
            }
        }
        Ok(rows)
    }

    /// Public trackers plus, last, this account's seeding tracker.
    pub async fn trackers(&self, key: Option<&str>) -> Vec<String> {
        let url = format!("{}/api/trackers", self.base);
        let lines: Vec<String> = match self.get(&url, 15, 1 << 20, key).await {
            Ok((s, body)) if s.is_success() => String::from_utf8_lossy(&body)
                .split_whitespace()
                .filter(|t| {
                    t.starts_with("udp://") || t.starts_with("http://") || t.starts_with("https://")
                })
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        };
        if lines.is_empty() {
            TRACKERS.iter().map(|s| s.to_string()).collect()
        } else {
            lines
        }
    }

    /// The licences Pirate Face lists, and repos approved one by one.
    pub async fn licenses(&self) -> Result<Value> {
        self.get_json("/api/licenses", 30, None)
            .await
            .ok_or_else(|| Error::Unreachable(self.base.clone()))
    }

    /// The oldest client version the site takes submissions from, if it says.
    pub async fn min_client_version(&self) -> Option<String> {
        let v = self.get_json("/api/cli", 15, None).await?;
        let min = v.get("minVersion")?.as_str()?;
        let ok = !min.is_empty()
            && min
                .split('.')
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        ok.then(|| min.to_owned())
    }

    pub async fn torrent_status(&self, infohash: &str) -> Option<TorrentStatus> {
        if !infohash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        serde_json::from_value(
            self.get_json(&format!("/api/torrents/{infohash}"), 15, None)
                .await?,
        )
        .ok()
    }

    /// This account's listed v1-only torrents as [{repo, infohash}]; None if the site did not answer.
    pub async fn my_torrents(&self, key: &str) -> Option<Vec<Value>> {
        self.get_json("/api/torrents?mine=1", 30, Some(key))
            .await?
            .get("torrents")?
            .as_array()
            .cloned()
    }
}

/// a < b for release numbers like 0.1.2 (a suffix such as .dev1 is ignored).
pub fn older(a: &str, b: &str) -> bool {
    let nums = |v: &str| -> Vec<u64> {
        v.split('.')
            .map_while(|p| {
                let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
                digits.parse().ok()
            })
            .collect()
    };
    nums(a) < nums(b)
}

#[cfg(test)]
mod tests {
    #[test]
    fn versions() {
        assert!(super::older("0.1.2", "0.1.10"));
        assert!(!super::older("0.3.0", "0.3.0"));
        assert!(super::older("0.2.9.dev1", "0.3"));
    }
}
