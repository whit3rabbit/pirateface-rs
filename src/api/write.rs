//! Routes that send data as this account (submit, upgrade, restore) and the anonymous rescue request.

use std::time::Duration;

use serde_json::{Value, json};

use super::SiteClient;
use crate::error::{Error, Result};
use crate::net::read_limited;

impl SiteClient {
    /// POST as this account. Returns (status, JSON answer); an error status comes back with the site's
    /// JSON or {"error": reason}. No answer at all is `Unreachable`.
    pub async fn post(
        &self,
        key: &str,
        path: &str,
        body: Vec<u8>,
        timeout: u64,
        content_type: &str,
    ) -> Result<(u16, Value)> {
        let resp = self
            .http
            .post(format!("{}{path}", self.base))
            .timeout(Duration::from_secs(timeout))
            .bearer_auth(key)
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(body)
            .send()
            .await
            .map_err(|e| Error::Unreachable(format!("{} ({e})", self.base)))?;
        let status = resp.status();
        let reason = status.canonical_reason().unwrap_or("error").to_owned();
        let bytes = read_limited(resp, 16 << 20).await.unwrap_or_default();
        let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({ "error": reason }));
        if status.is_success() && bytes.is_empty() {
            return Err(Error::Unreadable("the site sent an empty answer".into()));
        }
        Ok((status.as_u16(), value))
    }

    pub async fn post_json(
        &self,
        key: &str,
        path: &str,
        body: &Value,
        timeout: u64,
    ) -> Result<(u16, Value)> {
        self.post(
            key,
            path,
            serde_json::to_vec(body).map_err(|e| Error::Other(e.to_string()))?,
            timeout,
            "application/json",
        )
        .await
    }

    /// POST a community torrent.
    pub async fn submit(&self, key: &str, body: &Value) -> Result<(u16, Value)> {
        self.post_json(key, "/api/community-torrents", body, 120)
            .await
    }

    /// POST a hybrid rebuild of a v1-only torrent ({from, torrent, manifest}).
    pub async fn upgrade(&self, key: &str, body: &Value) -> Result<(u16, Value)> {
        self.post_json(key, "/api/torrents/upgrade", body, 120)
            .await
    }

    /// POST raw .torrent bytes to restore a listing's metadata.
    pub async fn restore(&self, key: &str, data: Vec<u8>) -> Result<(u16, Value)> {
        self.post(
            key,
            "/api/torrents/restore",
            data,
            60,
            "application/x-bittorrent",
        )
        .await
    }

    /// Ask Pirate Face to add a model it doesn't have yet. Best effort: every failure is ignored.
    pub async fn rescue(&self, repo: &str) {
        let _ = self
            .http
            .post(format!("{}/api/rescue", self.base))
            .timeout(Duration::from_secs(10))
            .json(&json!({ "repoId": repo }))
            .send()
            .await;
    }
}
