//! The three HTTP stacks and their redirect policies:
//! - the Pirate Face API never follows a redirect, so an API key is never carried to another host;
//! - Hugging Face follows redirects to its CDN; reqwest drops `Authorization` when a redirect leaves the
//!   origin host, and the token is only attached to requests for the configured HF host;
//! - web seeds carry no credentials and their bytes are verified, but a redirect may not leave the
//!   seed's own origin.

use std::time::Duration;

use reqwest::{Client, Response, StatusCode, redirect::Policy};

use crate::error::{Error, Result};

pub fn user_agent() -> String {
    format!("pirateface/{}", env!("CARGO_PKG_VERSION"))
}

fn builder() -> reqwest::ClientBuilder {
    Client::builder()
        .user_agent(user_agent())
        .connect_timeout(Duration::from_secs(15))
        .https_only(false)
}

pub fn site_client() -> Result<Client> {
    Ok(builder().redirect(Policy::none()).build()?)
}

pub fn hf_client() -> Result<Client> {
    Ok(builder().redirect(Policy::limited(10)).build()?)
}

/// For the user's own torrent client on this machine or LAN: no redirects, credentials stay put.
pub fn local_client() -> Result<Client> {
    Ok(builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(30))
        .build()?)
}

/// Web seeds are limited to pirateface.co or the PF_API host (checked on the first URL), so a redirect
/// may only stay on the origin it started from: a seed can't send pf to another host or the LAN.
pub fn webseed_client() -> Result<Client> {
    let policy = Policy::custom(|attempt| {
        let stays = attempt
            .previous()
            .first()
            .is_some_and(|first| same_origin(attempt.url(), first));
        if attempt.previous().len() > 10 {
            attempt.error("too many redirects")
        } else if stays {
            attempt.follow()
        } else {
            attempt.error("web seed redirected to another host")
        }
    });
    Ok(builder().redirect(policy).build()?)
}

/// A status worth asking again after a pause: timeout, rate limiting, an unfollowed 3xx, or a server error.
pub fn retryable(status: StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 425 | 429)
        || status.is_redirection()
        || status.is_server_error()
}

/// Read a response body, refusing more than `limit` bytes (untrusted remotes must not exhaust memory).
pub async fn read_limited(mut resp: Response, limit: usize) -> Result<Vec<u8>> {
    if resp.content_length().is_some_and(|n| n > limit as u64) {
        return Err(Error::Unreadable(format!("answer over {limit} bytes")));
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if out.len() + chunk.len() > limit {
            return Err(Error::Unreadable(format!("answer over {limit} bytes")));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// The host of a URL, lowercased.
pub fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()?
        .host_str()
        .map(str::to_ascii_lowercase)
}

/// True when two URLs share scheme, host (case-insensitive), and effective port, with no userinfo.
pub fn same_origin(a: &url::Url, b: &url::Url) -> bool {
    a.username().is_empty()
        && a.password().is_none()
        && a.scheme() == b.scheme()
        && a.host_str()
            .zip(b.host_str())
            .is_some_and(|(ah, bh)| ah.eq_ignore_ascii_case(bh))
        && a.port_or_known_default() == b.port_or_known_default()
}
