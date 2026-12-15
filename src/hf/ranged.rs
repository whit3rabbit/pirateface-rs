//! One large file over several HTTP connections (`PF_CONNECTIONS`): byte-range spans fetched at once and
//! written at their offsets. A hashing lane reads each finished span back in file order (from the page
//! cache) while later spans are still downloading, so the digest covers exactly the bytes on disk without
//! a second pass at the end. A server that ignores Range gets the single-stream path instead.
//! A failed attempt deletes its partial file (it has holes), so the next try starts over.

use std::collections::BTreeSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::{StreamExt, TryStreamExt, stream};
use reqwest::{RequestBuilder, StatusCode, header};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use super::fetch::{Progress, fetch_hashed};
use crate::error::{Error, IoContext, Result};
use crate::util::hash::Hasher;

/// Bytes per range request, as `pf work` streams them.
pub const SPAN: u64 = 32 << 20;
/// Below this a file is fetched in one stream: splitting it gains little and costs requests.
pub const MIN_SPLIT: u64 = 2 * SPAN;
/// Attempts per span before the whole file falls back to the next source.
const SPAN_ATTEMPTS: u32 = 2;

/// Whether `fetch_ranged` would split a file of this size over `connections`.
pub fn splits(size: Option<u64>, connections: usize) -> bool {
    connections > 1 && size.is_some_and(|s| s >= MIN_SPLIT)
}

enum SpanError {
    /// The server answered 200 to a Range request: it serves whole files only.
    NoRanges,
    Failed(Error),
}

impl From<Error> for SpanError {
    fn from(e: Error) -> Self {
        SpanError::Failed(e)
    }
}

/// GET `size` bytes into `tmp` over up to `connections` range requests at once, hashing them with
/// `hasher` in file order; returns the hex digest as `fetch_hashed` does. `tmp` is started over.
/// `fsync` as for `fetch_hashed`.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_ranged(
    make_request: impl Fn() -> RequestBuilder,
    tmp: &Path,
    size: u64,
    connections: usize,
    stall: Duration,
    progress: Progress<'_>,
    cancel: &CancellationToken,
    hasher: Option<Hasher>,
    fsync: bool,
) -> Result<Option<String>> {
    if let Some(parent) = tmp.parent() {
        tokio::fs::create_dir_all(parent).await.at(parent)?;
    }
    let file = tokio::fs::File::create(tmp).await.at(tmp)?;
    file.set_len(size).await.at(tmp)?;
    let spans: Vec<(u64, u64)> = (0..size.div_ceil(SPAN))
        .map(|i| (i * SPAN, ((i + 1) * SPAN).min(size)))
        .collect();
    let (tx, rx) = std::sync::mpsc::channel::<usize>();
    let lane = hasher.map(|h| {
        let (path, spans) = (tmp.to_path_buf(), spans.clone());
        tokio::task::spawn_blocking(move || hash_in_order(h, &path, &spans, rx))
    });
    let done = AtomicU64::new(0);
    progress(0);
    let fetched = stream::iter(spans.iter().copied().enumerate())
        .map(|(i, span)| {
            let (make_request, done) = (&make_request, &done);
            async move {
                fetch_span(make_request, tmp, span, stall, progress, done, cancel).await?;
                Ok::<usize, SpanError>(i)
            }
        })
        .buffer_unordered(connections.max(1))
        .try_for_each(|i| {
            // The lane only stops early on a read error, which its join reports below.
            let _ = tx.send(i);
            async { Ok(()) }
        })
        .await;
    drop(tx);
    let digest = match lane {
        Some(lane) => Some(lane.await.map_err(|e| Error::Other(e.to_string()))),
        None => None,
    };
    match fetched {
        Ok(()) => {}
        Err(SpanError::NoRanges) => {
            // The hasher went to the lane, which stopped: the caller hashes this file from disk.
            let _ = tokio::fs::remove_file(tmp).await;
            return fetch_hashed(
                make_request,
                tmp,
                Some(size),
                stall,
                progress,
                cancel,
                None,
                fsync,
            )
            .await;
        }
        Err(SpanError::Failed(e)) => {
            let _ = tokio::fs::remove_file(tmp).await;
            return Err(e);
        }
    }
    if fsync {
        file.sync_all().await.at(tmp)?;
    }
    match digest {
        Some(d) => d?.map(Some),
        None => Ok(None),
    }
}

/// One span: GET its byte range and write it at its offset, retrying once from the span's start.
async fn fetch_span(
    make_request: &impl Fn() -> RequestBuilder,
    tmp: &Path,
    (start, end): (u64, u64),
    stall: Duration,
    progress: Progress<'_>,
    done: &AtomicU64,
    cancel: &CancellationToken,
) -> std::result::Result<(), SpanError> {
    let mut last = Error::Unavailable("no attempt".into());
    for _ in 0..SPAN_ATTEMPTS {
        let mut written = 0u64;
        match span_once(make_request, tmp, (start, end), stall, cancel, &mut |n| {
            written += n;
            progress(done.fetch_add(n, Ordering::Relaxed) + n);
        })
        .await
        {
            Ok(()) => return Ok(()),
            Err(SpanError::Failed(Error::Cancelled)) => return Err(Error::Cancelled.into()),
            Err(SpanError::NoRanges) => return Err(SpanError::NoRanges),
            Err(SpanError::Failed(e)) => last = e,
        }
        // The retry rewrites the span from its start: take back what this attempt counted.
        done.fetch_sub(written, Ordering::Relaxed);
    }
    Err(last.into())
}

async fn span_once(
    make_request: &impl Fn() -> RequestBuilder,
    tmp: &Path,
    (start, end): (u64, u64),
    stall: Duration,
    cancel: &CancellationToken,
    counted: &mut (dyn FnMut(u64) + Send),
) -> std::result::Result<(), SpanError> {
    let timeout = || Error::Timeout(format!("stalled for {}s", stall.as_secs()));
    let req = make_request().header(header::RANGE, format!("bytes={start}-{}", end - 1));
    let mut resp = tokio::select! {
        r = tokio::time::timeout(stall, req.send()) => match r {
            Err(_) => return Err(timeout().into()),
            Ok(Err(e)) => return Err(Error::Unreachable(format!("download ({e})")).into()),
            Ok(Ok(r)) => r,
        },
        _ = cancel.cancelled() => return Err(Error::Cancelled.into()),
    };
    match resp.status() {
        StatusCode::PARTIAL_CONTENT => {}
        StatusCode::OK => return Err(SpanError::NoRanges),
        s => return Err(Error::Unavailable(format!("HTTP {}", s.as_u16())).into()),
    }
    let range = resp
        .headers()
        .get(header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes "))
        .and_then(|v| v.split_once('/'))
        .map(|(r, _)| r.to_owned());
    if range.as_deref() != Some(&format!("{start}-{}", end - 1)) {
        return Err(Error::Unavailable("the server sent a different byte range".into()).into());
    }
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(tmp)
        .await
        .at(tmp)?;
    let mut file = tokio::io::BufWriter::with_capacity(4 << 20, file);
    file.seek(SeekFrom::Start(start)).await.at(tmp)?;
    let mut got = 0u64;
    loop {
        let chunk = tokio::select! {
            c = tokio::time::timeout(stall, resp.chunk()) => match c {
                Err(_) => return Err(timeout().into()),
                Ok(Err(e)) => return Err(Error::Unreachable(format!("download interrupted ({e})")).into()),
                Ok(Ok(c)) => c,
            },
            _ = cancel.cancelled() => return Err(Error::Cancelled.into()),
        };
        let Some(chunk) = chunk else { break };
        got += chunk.len() as u64;
        if got > end - start {
            return Err(
                Error::Unavailable("the server sent more bytes than the range".into()).into(),
            );
        }
        file.write_all(&chunk).await.at(tmp)?;
        counted(chunk.len() as u64);
    }
    // Written before the hashing lane hears of it, so its read sees these bytes.
    file.flush().await.at(tmp)?;
    if got != end - start {
        return Err(
            Error::Unavailable(format!("short range: {got} of {} bytes", end - start)).into(),
        );
    }
    Ok(())
}

/// Hash `spans` of `path` in order as their indices arrive (in any order) on `rx`.
fn hash_in_order(
    mut h: Hasher,
    path: &PathBuf,
    spans: &[(u64, u64)],
    rx: std::sync::mpsc::Receiver<usize>,
) -> Result<String> {
    let mut f = std::fs::File::open(path).at(path)?;
    let mut buf = vec![0u8; 1 << 20];
    let (mut next, mut ready) = (0usize, BTreeSet::new());
    for i in rx {
        ready.insert(i);
        while ready.remove(&next) {
            let (start, end) = spans[next];
            f.seek(SeekFrom::Start(start)).at(path)?;
            let mut left = end - start;
            while left > 0 {
                let want = left.min(buf.len() as u64) as usize;
                f.read_exact(&mut buf[..want]).at(path)?;
                h.update(&buf[..want]);
                left -= want as u64;
            }
            next += 1;
        }
    }
    if next != spans.len() {
        return Err(Error::Unavailable(
            "the download stopped before its end".into(),
        ));
    }
    Ok(h.hex())
}
