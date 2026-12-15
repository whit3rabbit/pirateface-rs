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
        let (status, value) = self
            .post_parsed(key, path, body, timeout, content_type)
            .await?;
        let reason = status.canonical_reason().unwrap_or("error");
        let value = value.unwrap_or_else(|| json!({ "error": reason }));
        Ok((status.as_u16(), value))
    }

    /// `post` without the stand-in answer: None when the body is not JSON. An empty success is still
    /// `Unreadable`.
    async fn post_parsed(
        &self,
        key: &str,
        path: &str,
        body: Vec<u8>,
        timeout: u64,
        content_type: &str,
    ) -> Result<(reqwest::StatusCode, Option<Value>)> {
        let url = self.endpoint(path)?;
        let resp = self
            .http
            .post(&url)
            .timeout(Duration::from_secs(timeout))
            .bearer_auth(key)
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(body)
            .send()
            .await
            .map_err(|e| Error::Unreachable(format!("{} ({e})", self.base)))?;
        let status = resp.status();
        let bytes = read_limited(resp, 16 << 20).await.unwrap_or_default();
        if status.is_success() && bytes.is_empty() {
            return Err(Error::Unreadable("the site sent an empty answer".into()));
        }
        Ok((status, serde_json::from_slice(&bytes).ok()))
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

    /// POST JSON for pf work's lease endpoints, where an empty answer (204) is an answer. Returns
    /// (status, JSON or None for an empty body); never an error: no answer at all is status 0 with
    /// {"error": "could not reach ..."}, so the work loop can pause and ask again instead of stopping.
    pub async fn post_answer(
        &self,
        key: &str,
        path: &str,
        body: &Value,
        timeout: u64,
    ) -> (u16, Option<Value>) {
        let (code, answer, _) = self.post_answer_body(key, path, body, timeout).await;
        (code, answer)
    }

    /// `post_answer`, plus the body bytes as received (empty when there was none or it was not read):
    /// serde_json sorts object keys, so a message that shows the site's object parses these instead.
    pub async fn post_answer_body(
        &self,
        key: &str,
        path: &str,
        body: &Value,
        timeout: u64,
    ) -> (u16, Option<Value>, Vec<u8>) {
        let down = |why: String| {
            (
                0,
                Some(json!({ "error": format!("could not reach {} ({why})", self.base) })),
                Vec::new(),
            )
        };
        let data = match serde_json::to_vec(body) {
            Ok(d) => d,
            Err(e) => return down(e.to_string()),
        };
        let url = match self.endpoint(path) {
            Ok(u) => u,
            Err(e) => return down(e.to_string()),
        };
        let sent = self
            .http
            .post(&url)
            .timeout(Duration::from_secs(timeout))
            .bearer_auth(key)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(data)
            .send()
            .await;
        let resp = match sent {
            Ok(r) => r,
            Err(e) => return down(e.to_string()),
        };
        let status = resp.status();
        let reason = status.canonical_reason().unwrap_or("error").to_owned();
        let bytes = match read_limited(resp, 16 << 20).await {
            Ok(b) => b,
            // A cut-off success is no answer; an error status is still the site's answer.
            Err(e) if !status.is_client_error() && !status.is_server_error() => {
                return down(e.to_string());
            }
            Err(_) => Vec::new(),
        };
        let code = status.as_u16();
        if bytes.is_empty() {
            return match code {
                300.. => (code, Some(json!({ "error": reason })), bytes),
                _ => (code, None, bytes),
            };
        }
        match serde_json::from_slice(&bytes) {
            Ok(v) => (code, Some(v), bytes),
            Err(_) if code >= 300 => (code, Some(json!({ "error": reason })), bytes),
            // A 2xx that is not JSON (a captive portal, a proxy page) is not an answer to act on.
            Err(_) => down("its answer could not be read".into()),
        }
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

    /// POST raw .torrent bytes to restore a listing's metadata. A success whose body is not JSON is
    /// `Unreadable` (it must not pass for a restore); an error status keeps `post`'s stand-in answer.
    pub async fn restore(&self, key: &str, data: Vec<u8>) -> Result<(u16, Value)> {
        let (status, value) = self
            .post_parsed(
                key,
                "/api/torrents/restore",
                data,
                60,
                "application/x-bittorrent",
            )
            .await?;
        let reason = status.canonical_reason().unwrap_or("error");
        match value {
            Some(v) => Ok((status.as_u16(), v)),
            None if status.is_success() => {
                Err(Error::Unreadable("the site's answer was not JSON".into()))
            }
            None => Ok((status.as_u16(), json!({ "error": reason }))),
        }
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
