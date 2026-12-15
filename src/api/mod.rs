//! Everything that talks to pirateface.co. One request per call, never a redirect, and an outage is
//! never mistaken for an answer: `Error::Unreachable` starts a 30 s latch during which uncached calls
//! fail fast, so a dead site costs one timeout, not one per file.

mod listing;
pub mod models;
mod read;
mod trust;
mod write;

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use reqwest::{Client, StatusCode};

pub use listing::{Listing, ListingFile};
pub use models::{Entry, FileRoot, FileRow, ListedFile, Quant, SiteAnswer, TorrentStatus};
pub use read::older;
pub use trust::MAX_HASHES_PER_CALL;

use crate::config::{Config, MAX_TORRENT_BYTES};
use crate::error::{Error, Result};
use crate::net::{read_limited, retryable, same_origin, site_client};

const UNREACHABLE_FOR: Duration = Duration::from_secs(30);
/// Fallback when the site doesn't answer `/api/trackers`.
pub const TRACKERS: [&str; 2] = [
    "udp://tracker.pirateface.co:6969/announce",
    "http://tracker.pirateface.co:6969/announce",
];
const JSON_LIMIT: usize = 16 << 20;

type AnswerKey = (String, Option<String>);

pub struct SiteClient {
    http: Client,
    base: String,
    down_until: Mutex<Option<Instant>>,
    answers: Mutex<HashMap<AnswerKey, SiteAnswer>>,
}

impl SiteClient {
    pub fn new(config: &Config) -> Result<Self> {
        if !config.api.starts_with("https://") {
            tracing::warn!("PF_API is not https: {}", config.api);
        }
        Ok(SiteClient {
            http: site_client()?,
            base: config.api.trim_end_matches('/').to_owned(),
            down_until: Mutex::new(None),
            answers: Mutex::new(HashMap::new()),
        })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub(crate) fn endpoint(&self, path: &str) -> Result<String> {
        if !path.starts_with('/') || path.starts_with("//") {
            return Err(Error::Invalid("invalid site API path".into()));
        }
        let raw = format!("{}{path}", self.base);
        let base = url::Url::parse(&self.base).map_err(|e| Error::Invalid(e.to_string()))?;
        let full = url::Url::parse(&raw).map_err(|e| Error::Invalid(e.to_string()))?;
        if !same_origin(&full, &base) {
            return Err(Error::Invalid(
                "site API path leaves configured origin".into(),
            ));
        }
        Ok(raw)
    }

    fn is_down(&self) -> bool {
        self.down_until
            .lock()
            .map(|d| d.is_some_and(|t| Instant::now() < t))
            .unwrap_or(false)
    }

    pub(crate) fn mark_down(&self) {
        if let Ok(mut d) = self.down_until.lock() {
            *d = Some(Instant::now() + UNREACHABLE_FOR);
        }
    }

    fn unreachable(&self) -> Error {
        Error::Unreachable(self.base.clone())
    }

    /// (status, body) of a GET. No answer at all, a retryable status or an unfollowed redirect is
    /// `Unreachable`; an error answer's body is kept when it can be read.
    pub(crate) async fn get(
        &self,
        url: &str,
        timeout: u64,
        limit: usize,
        key: Option<&str>,
    ) -> Result<(StatusCode, Vec<u8>)> {
        if self.is_down() {
            return Err(self.unreachable());
        }
        let mut req = self.http.get(url).timeout(Duration::from_secs(timeout));
        if let Some(k) = key {
            req = req.bearer_auth(k);
        }
        let resp = match req.send().await {
            Ok(r) => r,
            Err(_) => {
                self.mark_down();
                return Err(self.unreachable());
            }
        };
        let status = resp.status();
        if retryable(status) {
            self.mark_down();
            return Err(self.unreachable());
        }
        match read_limited(resp, limit).await {
            Ok(body) => Ok((status, body)),
            Err(Error::Unreadable(m)) => Err(Error::Unreadable(m)),
            Err(_) if status.as_u16() >= 400 => Ok((status, Vec::new())),
            Err(_) => {
                self.mark_down();
                Err(self.unreachable())
            }
        }
    }

    /// parse(body) of a 2xx JSON answer; None for any error status, outage or unparsable body.
    pub(crate) async fn get_json(
        &self,
        path: &str,
        timeout: u64,
        key: Option<&str>,
    ) -> Option<serde_json::Value> {
        let url = self.endpoint(path).ok()?;
        let (status, body) = self.get(&url, timeout, JSON_LIMIT, key).await.ok()?;
        if status.as_u16() >= 400 {
            return None;
        }
        serde_json::from_slice(&body).ok()
    }

    /// The site's answer about a repo (optionally one quant). Answers are kept for the process; an
    /// outage never is.
    pub async fn lookup(&self, repo: &str, quant: Option<&str>) -> Result<SiteAnswer> {
        let key = (repo.to_owned(), quant.map(str::to_owned));
        if let Some(a) = self.answers.lock().ok().and_then(|m| m.get(&key).cloned()) {
            return Ok(a);
        }
        let mut url = url::Url::parse(&format!("{}/api/torrents", self.base))
            .map_err(|e| Error::Invalid(e.to_string()))?;
        url.query_pairs_mut().append_pair("repo", repo);
        if let Some(q) = quant {
            url.query_pairs_mut().append_pair("quant", q);
        }
        let (status, body) = self.get(url.as_str(), 10, JSON_LIMIT, None).await?;
        let code = status.as_u16();
        let answer = if code == 404 {
            SiteAnswer::NotListed
        } else if code >= 400 && code != 401 && code != 403 {
            SiteAnswer::Unusable
        } else {
            // HTML from a captive portal, proxy or WAF is an outage, not an answer: an HTML 403 must not
            // send the user off to accept licence terms.
            let json: serde_json::Value = serde_json::from_slice(&body).map_err(|_| {
                self.mark_down();
                Error::Unreachable(format!("{} (its answer could not be read)", self.base))
            })?;
            if code == 401 || code == 403 {
                SiteAnswer::LicenseRequired
            } else {
                serde_json::from_value::<Entry>(json)
                    .map_or(SiteAnswer::Unusable, |e| SiteAnswer::Found(Box::new(e)))
            }
        };
        if let Ok(mut m) = self.answers.lock() {
            m.insert(key, answer.clone());
        }
        Ok(answer)
    }

    /// The .torrent at a site path (as the API names it), or None when the site says there is none or
    /// it is over the size limit. Only paths on the site itself are fetched.
    pub async fn torrent_bytes(&self, path: &str) -> Result<Option<Vec<u8>>> {
        let Ok(url) = self.endpoint(path) else {
            return Ok(None);
        };
        let (status, data) = match self.get(&url, 30, MAX_TORRENT_BYTES, None).await {
            Err(Error::Unreadable(_)) => return Ok(None),
            other => other?,
        };
        Ok((status.as_u16() < 400 && !data.is_empty()).then_some(data))
    }
}
