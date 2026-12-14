//! The trust API (`pf origin`): where files with these sha256 digests came from.

use std::time::Duration;

use serde_json::json;

use super::{JSON_LIMIT, SiteClient};
use crate::error::{Error, Result};
use crate::net::{read_limited, retryable};

/// The site's documented cap on hashes per request.
pub const MAX_HASHES_PER_CALL: usize = 200;

/// An error and its causes on one line (reqwest's own message leaves out why a connection failed).
fn chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut src = e.source();
    while let Some(s) = src {
        out.push_str(": ");
        out.push_str(&s.to_string());
        src = s.source();
    }
    out
}

impl SiteClient {
    /// (status, raw body) of POST /api/trust/by-sha256 for up to `MAX_HASHES_PER_CALL` hashes, for any
    /// 2xx. No key is sent and no redirect followed. No answer, a server error or a redirect is
    /// `Unreachable`; another error status is `Unreadable`.
    pub async fn trust_by_sha256(&self, hashes: &[String]) -> Result<(u16, Vec<u8>)> {
        if hashes.len() > MAX_HASHES_PER_CALL {
            return Err(Error::Invalid(format!(
                "at most {MAX_HASHES_PER_CALL} hashes per trust request"
            )));
        }
        let resp = self
            .http
            .post(format!("{}/api/trust/by-sha256", self.base))
            .timeout(Duration::from_secs(30))
            .json(&json!({ "hashes": hashes }))
            .send()
            .await
            .map_err(|e| Error::Unreachable(chain(&e)))?;
        let status = resp.status();
        if !status.is_success() {
            // urllib's wording, which the Python client shows in its error line.
            let msg = format!(
                "HTTP Error {}: {}",
                status.as_u16(),
                status.canonical_reason().unwrap_or("error")
            );
            return Err(if retryable(status) {
                Error::Unreachable(msg)
            } else {
                Error::Unreadable(msg)
            });
        }
        Ok((status.as_u16(), read_limited(resp, JSON_LIMIT).await?))
    }
}
