//! Reads one file from Hugging Face at a pinned revision, for the hasher, through memory only.
//! `Stream` is a blocking `Read` (the hasher runs on a blocking thread) fed by async span fetches,
//! up to --connections spans ahead of the reader.

mod fetch;

use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};
use tokio_util::sync::CancellationToken;

use fetch::Fetcher;
pub use fetch::{RateLimiter, SPAN};

use super::errors::{WorkError, WorkResult};
use super::job::truthy;
use super::resumable::ResumableSha256;
use crate::hf::HfClient;
use crate::hf::client::quote_segment;
use crate::net::read_limited;

/// HTTP connections per file by default, and the most allowed.
pub const CONNECTIONS: usize = 4;
pub const MAX_CONNECTIONS: usize = 8;

/// Refuse a gated or private repo before any file bytes are downloaded. The check carries no token on
/// purpose: the worker's HF_TOKEN must never decide that a repo is fine to publish. Anything short of a
/// clean answer (an error status, no answer, a body that is not an object) means the repo could not
/// be verified, not that it is public, so nothing streams.
pub async fn ensure_public_repo(hf: &HfClient, repo: &str, revision: &str) -> WorkResult<()> {
    let rev = if revision.is_empty() {
        "main"
    } else {
        revision
    };
    let url = format!(
        "{}/api/models/{repo}/revision/{}",
        hf.endpoint(),
        quote_segment(rev)
    );
    let unverified = |why: String| {
        WorkError::Unreachable(format!(
            "could not verify {repo} is public ({why}); refusing to stream unverified"
        ))
    };
    let resp = hf
        .http()
        .get(&url)
        .timeout(Duration::from_secs(fetch::TIMEOUT))
        .send()
        .await
        .map_err(|e| unverified(e.to_string()))?;
    let code = resp.status().as_u16();
    if code >= 300 {
        return Err(unverified(format!("HTTP {code}")));
    }
    let body = read_limited(resp, 64 << 20)
        .await
        .map_err(|e| unverified(e.to_string()))?;
    let data: Value = serde_json::from_slice(&body).map_err(|e| unverified(e.to_string()))?;
    if !data.is_object() {
        return Err(unverified("unexpected body".into()));
    }
    if data.get("gated").is_some_and(truthy) || data.get("private").is_some_and(truthy) {
        return Err(WorkError::Failed(format!(
            "{repo} is gated or private; refusing to stream it"
        )));
    }
    Ok(())
}

/// Called with every count of bytes the stream delivers (the lease heartbeat and progress bar). An
/// error (a lost lease) ends the read.
pub type OnRead = Arc<dyn Fn(u64) -> WorkResult<()> + Send + Sync>;

/// What a stream needs from its build: the runtime that runs its fetches, and the shared pieces.
#[derive(Clone)]
pub struct StreamCtx {
    pub handle: Handle,
    pub hf: Arc<HfClient>,
    pub repo: String,
    pub revision: String,
    pub on_read: OnRead,
    pub rate: Option<Arc<RateLimiter>>,
    pub connections: usize,
    pub cancel: CancellationToken,
    /// Lookahead spans shared by every stream of a build. Each stream also always has one span of its
    /// own in flight, so peak memory is about (2 x streams + this) x SPAN, whatever --connections and
    /// --hashing-threads multiply to.
    pub spans: Arc<Semaphore>,
}

impl StreamCtx {
    /// The shared lookahead for `connections` per stream: one span is each stream's own, so a single
    /// stream gets exactly `connections` in flight, as before.
    pub fn lookahead(connections: usize) -> Arc<Semaphore> {
        Arc::new(Semaphore::new(connections.saturating_sub(1)))
    }
}

/// A span's bytes, and the lookahead permit that pays for them (None for the stream's own span).
type Span = oneshot::Receiver<(WorkResult<Vec<u8>>, Option<OwnedSemaphorePermit>)>;

/// One file. Reads fill the caller's buffer until the end, hash what they return, and record the
/// digest and size once a read returns nothing.
pub struct Stream {
    fetcher: Arc<Fetcher>,
    handle: Handle,
    next: u64,
    length: u64,
    ahead: VecDeque<Span>,
    connections: usize,
    spans: Arc<Semaphore>,
    chunk: Vec<u8>,
    /// The permit for `chunk`, released once it is read.
    held: Option<OwnedSemaphorePermit>,
    at: usize,
    sha: Arc<Mutex<ResumableSha256>>,
    size: u64,
    expected: Option<u64>,
    finished: Option<(String, u64)>,
    error: Option<WorkError>,
    on_read: OnRead,
}

impl Stream {
    /// A stream from `offset`, its whole-file hash `sha` already holding the bytes before it.
    /// `expected`: the leased size, checked at the end so a truncated download fails loudly.
    pub fn open(
        ctx: &StreamCtx,
        path: &str,
        offset: u64,
        sha: ResumableSha256,
        expected: Option<u64>,
    ) -> WorkResult<Self> {
        let url = ctx.hf.file_url(&ctx.repo, &ctx.revision, path);
        let cancel = ctx.cancel.child_token();
        let fetcher = Arc::new(Fetcher::new(
            ctx.hf.clone(),
            url,
            path,
            ctx.rate.clone(),
            cancel,
        ));
        let length = ctx.handle.block_on(fetcher.discover(offset, expected))?;
        let mut stream = Stream {
            fetcher,
            handle: ctx.handle.clone(),
            next: offset,
            length,
            ahead: VecDeque::new(),
            connections: ctx.connections.max(1),
            spans: ctx.spans.clone(),
            chunk: Vec::new(),
            held: None,
            at: 0,
            sha: Arc::new(Mutex::new(sha)),
            size: offset,
            expected,
            finished: None,
            error: None,
            on_read: ctx.on_read.clone(),
        };
        stream.top_up();
        Ok(stream)
    }

    /// Start one more span. Beyond the stream's own one it needs a lookahead permit, taken without
    /// waiting: a reader that waited for one could hold up every other stream's reader.
    fn submit(&mut self) -> bool {
        if self.next >= self.length {
            return false;
        }
        let permit = if self.ahead.is_empty() {
            None // the stream's own span: it never waits on the others
        } else {
            match self.spans.clone().try_acquire_owned() {
                Ok(p) => Some(p),
                Err(_) => return false,
            }
        };
        let (start, end) = (
            self.next,
            self.next.saturating_add(SPAN).min(self.length) - 1,
        );
        self.next = end.saturating_add(1);
        let (tx, rx) = oneshot::channel();
        let f = self.fetcher.clone();
        self.handle.spawn(async move {
            let _ = tx.send((f.fetch(start, end).await, permit));
        });
        self.ahead.push_back(rx);
        true
    }

    /// Up to `connections` spans in flight, as far as the shared lookahead allows.
    fn top_up(&mut self) {
        while self.ahead.len() < self.connections && self.submit() {}
    }

    /// The next span in file order, or None at the end of the file.
    fn next_chunk(&mut self) -> WorkResult<Option<Vec<u8>>> {
        // The spent chunk is read: free its memory and permit before waiting on the next.
        (self.chunk, self.at, self.held) = (Vec::new(), 0, None);
        let Some(rx) = self.ahead.pop_front() else {
            return Ok(None);
        };
        self.top_up();
        match rx.blocking_recv() {
            Ok((Ok(data), permit)) => {
                self.held = permit;
                Ok(Some(data))
            }
            Ok((Err(e), _)) => Err(e),
            Err(_) => Err(WorkError::Stopped),
        }
    }

    /// The whole-file hash, shared so a piece checkpoint can save it mid-file.
    pub fn sha(&self) -> Arc<Mutex<ResumableSha256>> {
        self.sha.clone()
    }

    /// (sha256 hex, size) once the stream has ended.
    pub fn finished(&self) -> Option<(String, u64)> {
        self.finished.clone()
    }

    fn fill(&mut self, buf: &mut [u8]) -> WorkResult<usize> {
        let mut n = 0;
        while n < buf.len() {
            if self.at == self.chunk.len() {
                match self.next_chunk()? {
                    Some(c) => (self.chunk, self.at) = (c, 0),
                    None => break,
                }
                continue;
            }
            let take = (buf.len() - n).min(self.chunk.len() - self.at);
            buf[n..n + take].copy_from_slice(&self.chunk[self.at..self.at + take]);
            (n, self.at) = (n + take, self.at + take);
        }
        Ok(n)
    }

    fn read_checked(&mut self, buf: &mut [u8]) -> WorkResult<usize> {
        if let Some(e) = &self.error {
            return Err(e.clone());
        }
        if self.fetcher.cancel.is_cancelled() {
            return Err(WorkError::Stopped);
        }
        let n = self
            .fill(buf)
            .inspect_err(|e| self.error = Some(e.clone()))?;
        if n > 0 {
            self.size += n as u64;
            if let Some(e) = self.expected.filter(|&e| self.size > e) {
                let err = WorkError::Failed(format!(
                    "{}: read from Hugging Face exceeded expected {e} bytes",
                    self.fetcher.path
                ));
                self.error = Some(err.clone());
                return Err(err);
            }
            // A poisoned hash has lost bytes: never report a digest from it.
            self.sha.lock().map_err(|_| poisoned())?.update(&buf[..n]);
            (self.on_read)(n as u64)?;
        } else if self.finished.is_none() {
            if let Some(e) = self.expected.filter(|e| self.size < *e) {
                return Err(WorkError::Failed(format!(
                    "{}: short read from Hugging Face: expected {e} bytes, got {}",
                    self.fetcher.path, self.size
                )));
            }
            let digest = self.sha.lock().map_err(|_| poisoned())?.hexdigest();
            self.finished = Some((digest, self.size));
        }
        Ok(n)
    }
}

fn poisoned() -> WorkError {
    WorkError::Local("hash state poisoned".into())
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.read_checked(buf).map_err(WorkError::into_io)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // Outstanding span fetches stop with the stream.
        self.fetcher.cancel.cancel();
    }
}

#[cfg(test)]
mod tests;
