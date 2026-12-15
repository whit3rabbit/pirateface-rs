//! One file's bytes from Hugging Face as 32 MiB HTTP Range spans. The first request is redirected to
//! the CDN; later spans go straight to that link (without the token when it is another host) while it
//! lasts, and back to Hugging Face when the CDN refuses. A connection that drops part way is reopened
//! where it stopped; waits honour Retry-After, capped at 300 s.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::{Response, header};
use tokio_util::sync::CancellationToken;

use crate::hf::HfClient;
use crate::work::errors::{WorkError, WorkResult};

pub const ATTEMPTS: u32 = 3;
/// Waiting is the whole answer for these: an outage, not an answer.
const WAIT_FOR: [u16; 4] = [408, 425, 429, 503];
const MAX_WAIT: f64 = 300.0;
pub const TIMEOUT: u64 = 60;
pub const CDN_TIMEOUT: u64 = 5;
pub const SPAN: u64 = 32 << 20;

/// Paces streamed bytes to one shared maximum rate across every stream of a build.
pub struct RateLimiter {
    bytes_per_second: f64,
    state: Mutex<(Option<Instant>, u64)>,
}

impl RateLimiter {
    pub fn new(bytes_per_second: f64) -> Self {
        RateLimiter {
            bytes_per_second,
            state: Mutex::new((None, 0)),
        }
    }

    /// Bytes counted so far.
    pub fn bytes_read(&self) -> u64 {
        self.state.lock().map(|s| s.1).unwrap_or(0)
    }

    /// Reserve `count` bytes of the shared budget, then sleep outside the lock until it is due.
    pub async fn wait(&self, count: u64) {
        let deadline = {
            let Ok(mut s) = self.state.lock() else { return };
            let started = *s.0.get_or_insert_with(Instant::now);
            s.1 += count;
            // A rate that is not a positive finite number gives no usable deadline: no pacing, rather
            // than a panic (`run_consented` refuses such rates; this guards other callers).
            let due = Duration::try_from_secs_f64(s.1 as f64 / self.bytes_per_second)
                .ok()
                .and_then(|d| started.checked_add(d));
            match due {
                Some(t) => t,
                None => return,
            }
        };
        tokio::time::sleep_until(deadline.into()).await;
    }
}

/// Why one request did not give a usable response.
enum Fail {
    /// A 4xx that waiting will not change.
    Refused(String),
    Http(u16, String, Option<f64>),
    Net(String),
    Work(WorkError),
}

/// A refusal from `open` as the job failure it is when there is no other link to try.
fn refusal(e: Result<String, WorkError>) -> WorkError {
    match e {
        Ok(why) => WorkError::Failed(why),
        Err(w) => w,
    }
}

fn backoff(attempt: u32) -> f64 {
    f64::from(1u32 << attempt.min(16))
}

pub struct Fetcher {
    pub hf: Arc<HfClient>,
    pub url: String,
    pub path: String,
    /// The link spans come from, and whether it may carry the token (same host as `url`).
    direct: Mutex<(String, bool)>,
    pub rate: Option<Arc<RateLimiter>>,
    pub cancel: CancellationToken,
}

impl Fetcher {
    pub fn new(
        hf: Arc<HfClient>,
        url: String,
        path: &str,
        rate: Option<Arc<RateLimiter>>,
        cancel: CancellationToken,
    ) -> Self {
        Fetcher {
            direct: Mutex::new((url.clone(), true)),
            hf,
            url,
            path: path.to_owned(),
            rate,
            cancel,
        }
    }

    async fn pause(&self, seconds: f64) -> WorkResult<()> {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs_f64(seconds)) => Ok(()),
            _ = self.cancel.cancelled() => Err(WorkError::Stopped),
        }
    }

    async fn open_once(
        &self,
        url: &str,
        auth: bool,
        start: u64,
        end: u64,
        timeout: u64,
    ) -> Result<(Response, u64), Fail> {
        let mut req = self
            .hf
            .http()
            .get(url)
            .header(header::RANGE, format!("bytes={start}-{end}"));
        if auth {
            req = self.hf.authed(req, url);
        }
        let sent = tokio::select! {
            r = tokio::time::timeout(Duration::from_secs(timeout), req.send()) => r,
            _ = self.cancel.cancelled() => return Err(Fail::Work(WorkError::Stopped)),
        };
        let resp = match sent {
            Err(_) => return Err(Fail::Net("timed out".into())),
            Ok(Err(e)) => return Err(Fail::Net(e.to_string())),
            Ok(Ok(r)) => r,
        };
        let code = resp.status().as_u16();
        if code >= 300 {
            let after = resp
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<f64>().ok());
            let reason = resp
                .status()
                .canonical_reason()
                .unwrap_or("error")
                .to_owned();
            if !WAIT_FOR.contains(&code) && (400..500).contains(&code) {
                return Err(Fail::Refused(format!(
                    "{}: Hugging Face refused the request ({code})",
                    self.path
                )));
            }
            return Err(Fail::Http(code, reason, after));
        }
        let path = &self.path;
        if code != 206 {
            return Err(Fail::Work(WorkError::Failed(format!(
                "{path}: Hugging Face would not serve the download from byte {start}"
            ))));
        }
        let range = resp
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("bytes "))
            .and_then(|v| {
                let (span, total) = v.split_once('/')?;
                let (a, b) = span.split_once('-')?;
                Some((
                    a.parse::<u64>().ok()?,
                    b.parse::<u64>().ok()?,
                    total.parse::<u64>().ok()?,
                ))
            });
        match range {
            Some((first, last, total))
                if first == start && total > 0 && last == end.min(total - 1) =>
            {
                Ok((resp, total))
            }
            _ => Err(Fail::Work(WorkError::Failed(format!(
                "{path}: Hugging Face returned an unexpected download range"
            )))),
        }
    }

    /// (response, the file's full length) for bytes start..=end, retrying the connection. A refusal
    /// comes back as `Err(Ok(why))` so a CDN refusal can fall back to Hugging Face.
    async fn open(
        &self,
        url: &str,
        auth: bool,
        start: u64,
        end: u64,
        timeout: u64,
    ) -> Result<(Response, u64), Result<String, WorkError>> {
        let mut last = Fail::Net("no attempt".into());
        for attempt in 0..ATTEMPTS {
            let delay = match self.open_once(url, auth, start, end, timeout).await {
                Ok(r) => return Ok(r),
                Err(Fail::Refused(why)) => return Err(Ok(why)),
                Err(Fail::Work(e)) => return Err(Err(e)),
                Err(Fail::Http(code, reason, after)) => {
                    let wait = after
                        .filter(|s| *s > 0.0)
                        .map_or(backoff(attempt), |s| s.min(MAX_WAIT));
                    last = Fail::Http(code, reason, after);
                    wait
                }
                Err(Fail::Net(e)) => {
                    last = Fail::Net(e);
                    backoff(attempt)
                }
            };
            if attempt < ATTEMPTS - 1 {
                self.pause(delay).await.map_err(Err)?;
            }
        }
        let path = &self.path;
        Err(Err(WorkError::Unreachable(match last {
            Fail::Http(code, _, _) if WAIT_FOR.contains(&code) => {
                let why = if code == 429 {
                    "is rate limiting this run"
                } else {
                    "is temporarily unavailable"
                };
                format!("{path}: Hugging Face {why} ({code}) after {ATTEMPTS} attempts")
            }
            Fail::Http(code, reason, _) => {
                format!("could not open {path} on Hugging Face: HTTP Error {code}: {reason}")
            }
            Fail::Net(e) | Fail::Refused(e) => {
                format!("could not open {path} on Hugging Face: {e}")
            }
            Fail::Work(e) => format!("could not open {path} on Hugging Face: {e}"),
        })))
    }

    /// The link `resp` was served from, and whether the token may go there.
    fn direct_of(&self, resp: &Response) -> (String, bool) {
        let origin = url::Url::parse(&self.url).ok();
        let same = origin.is_some_and(|o| {
            o.scheme() == resp.url().scheme()
                && o.host_str() == resp.url().host_str()
                && o.port_or_known_default() == resp.url().port_or_known_default()
        });
        (resp.url().to_string(), same)
    }

    /// The file's length, from a probe for the first span, which also finds the CDN link.
    pub async fn discover(&self, offset: u64, expected: Option<u64>) -> WorkResult<u64> {
        if let Some(e) = expected.filter(|e| offset >= *e) {
            return Ok(e);
        }
        let (resp, length) = self
            .open(
                &self.url,
                true,
                offset,
                offset.saturating_add(SPAN - 1),
                TIMEOUT,
            )
            .await
            .map_err(refusal)?;
        if let Some(e) = expected.filter(|&e| length != e) {
            return Err(WorkError::Failed(format!(
                "{}: size mismatch on Hugging Face (expected {e} bytes, got {length})",
                self.path
            )));
        }
        if let Ok(mut d) = self.direct.lock() {
            *d = self.direct_of(&resp);
        }
        Ok(length)
    }

    /// A response for bytes start..=end, from the CDN link while it lasts; with its read timeout.
    async fn connect(&self, start: u64, end: u64) -> WorkResult<(Response, u64)> {
        let (url, auth) = self
            .direct
            .lock()
            .map(|d| d.clone())
            .unwrap_or_else(|_| (self.url.clone(), true));
        if url != self.url {
            match self.open(&url, auth, start, end, CDN_TIMEOUT).await {
                Ok((resp, _)) => return Ok((resp, CDN_TIMEOUT)),
                Err(Ok(_refused)) => {}
                Err(Err(e)) => return Err(e),
            }
        }
        let (resp, _) = self
            .open(&self.url, true, start, end, TIMEOUT)
            .await
            .map_err(refusal)?;
        if let Ok(mut d) = self.direct.lock() {
            *d = self.direct_of(&resp);
        }
        Ok((resp, TIMEOUT))
    }

    /// Bytes start..=end of the file. A connection that drops is reopened where it stopped; after
    /// ATTEMPTS drops in a row the span fails.
    pub async fn fetch(self: Arc<Self>, start: u64, end: u64) -> WorkResult<Vec<u8>> {
        let want = (end - start + 1) as usize;
        let mut buf = Vec::with_capacity(want);
        let (mut drops, mut resp) = (0u32, None::<(Response, u64)>);
        while buf.len() < want {
            if self.cancel.is_cancelled() {
                return Err(WorkError::Stopped);
            }
            let (r, timeout) = match resp.as_mut() {
                Some(r) => r,
                None => resp.insert(self.connect(start + buf.len() as u64, end).await?),
            };
            let read = tokio::select! {
                c = tokio::time::timeout(Duration::from_secs(*timeout), r.chunk()) => c,
                _ = self.cancel.cancelled() => return Err(WorkError::Stopped),
            };
            let (error, stalled) = match read {
                Ok(Ok(Some(part))) if !part.is_empty() => {
                    let take = part.len().min(want - buf.len());
                    buf.extend_from_slice(&part[..take]);
                    drops = 0;
                    if let Some(rate) = &self.rate {
                        tokio::select! {
                            _ = rate.wait(take as u64) => {}
                            _ = self.cancel.cancelled() => return Err(WorkError::Stopped),
                        }
                    }
                    continue;
                }
                Ok(Ok(_)) => (None, false),
                Ok(Err(e)) => (Some(e.to_string()), false),
                Err(_) => (Some("timed out".to_owned()), true),
            };
            drops += 1;
            resp = None;
            if drops > ATTEMPTS {
                return Err(WorkError::Unreachable(format!(
                    "{}: the connection to Hugging Face kept dropping ({})",
                    self.path,
                    error.as_deref().unwrap_or("ended early")
                )));
            }
            // A stall already waited out its timeout: reconnect at once.
            if !stalled {
                self.pause(backoff(drops)).await?;
            }
        }
        Ok(buf)
    }
}
