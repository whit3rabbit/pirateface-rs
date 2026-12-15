//! Resumable HTTP download of one file into a temp path. The caller verifies and places it.

use std::path::Path;
use std::time::Duration;

use reqwest::{RequestBuilder, StatusCode, header};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::error::{Error, IoContext, Result};
use crate::util::hash::Hasher;

const WRITE_BUFFER: usize = 4 << 20;
const HASH_BATCH: usize = 1 << 20;

/// Progress callback: total bytes of this file received so far (written to disk by the end).
pub type Progress<'a> = &'a (dyn Fn(u64) + Send + Sync);

/// GET `req` into `tmp`, resuming from what is already there when the server honours a Range request.
/// `stall`: no bytes for this long is an error. The final size must equal `size` when it is known.
pub async fn fetch_to(
    make_request: impl Fn() -> RequestBuilder,
    tmp: &Path,
    size: Option<u64>,
    stall: Duration,
    progress: Progress<'_>,
    cancel: &CancellationToken,
) -> Result<()> {
    fetch_hashed(make_request, tmp, size, stall, progress, cancel, None, true)
        .await
        .map(|_| ())
}

/// `fetch_to`, also feeding every byte of the finished file to `hasher` (a resumed prefix is read back
/// from disk first) and returning its hex digest, so the caller can check it without a second read.
/// Hashing runs on a blocking thread alongside the download. `fsync`: flush the file to the drive
/// before returning (false only for `PF_NO_FSYNC`).
#[allow(clippy::too_many_arguments)]
pub async fn fetch_hashed(
    make_request: impl Fn() -> RequestBuilder,
    tmp: &Path,
    size: Option<u64>,
    stall: Duration,
    progress: Progress<'_>,
    cancel: &CancellationToken,
    hasher: Option<Hasher>,
    fsync: bool,
) -> Result<Option<String>> {
    if let Some(parent) = tmp.parent() {
        tokio::fs::create_dir_all(parent).await.at(parent)?;
    }
    let mut have = tokio::fs::metadata(tmp).await.map(|m| m.len()).unwrap_or(0);
    if size.is_some_and(|s| have > s) {
        have = 0;
    }
    if size == Some(have) && have > 0 {
        progress(have);
        // Complete from an earlier run: hash it from disk.
        let Some(h) = hasher else { return Ok(None) };
        return feed::<Vec<u8>>(h, tmp.to_path_buf(), have, None)
            .await
            .map(Some);
    }
    let mut req = make_request();
    if have > 0 {
        req = req.header(header::RANGE, format!("bytes={have}-"));
    }
    let resp = tokio::select! {
        r = tokio::time::timeout(stall, req.send()) => match r {
            Err(_) => return Err(Error::Timeout(format!("stalled for {}s", stall.as_secs()))),
            Ok(Err(e)) => return Err(Error::Unreachable(format!("download ({e})"))),
            Ok(Ok(r)) => r,
        },
        _ = cancel.cancelled() => return Err(Error::Cancelled),
    };
    let status = resp.status();
    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        // What is on disk is not a prefix the server knows: start over next time.
        let _ = tokio::fs::remove_file(tmp).await;
        return Err(Error::Unavailable(
            "the server refused to resume; retry".into(),
        ));
    }
    if !status.is_success() {
        return Err(Error::Unavailable(format!("HTTP {}", status.as_u16())));
    }
    let resumed = status == StatusCode::PARTIAL_CONTENT && have > 0;
    if resumed {
        let start = resp
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("bytes "))
            .and_then(|v| v.split('-').next())
            .and_then(|v| v.parse::<u64>().ok());
        if start != Some(have) {
            let _ = tokio::fs::remove_file(tmp).await;
            return Err(Error::Unavailable(
                "the server resumed at the wrong offset".into(),
            ));
        }
    }
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(resumed)
        .truncate(!resumed)
        .open(tmp)
        .await
        .at(tmp)?;
    // Network chunks are small (often 16 KiB); each unbuffered write is its own blocking-pool trip.
    let mut file = tokio::io::BufWriter::with_capacity(WRITE_BUFFER, file);
    let mut done = if resumed { have } else { 0 };
    progress(done);
    // Bounded, so a slow hasher holds the download back instead of buffering it in memory.
    let (tx, lane) = match hasher {
        Some(h) => {
            let (tx, rx) = tokio::sync::mpsc::channel(8);
            (Some(tx), Some(feed(h, tmp.to_path_buf(), done, Some(rx))))
        }
        None => (None, None),
    };
    let lane = lane.map(tokio::spawn);
    let (mut pending, mut pending_bytes) = (Vec::new(), 0usize);
    let mut resp = resp;
    loop {
        let chunk = tokio::select! {
            c = tokio::time::timeout(stall, resp.chunk()) => match c {
                Err(_) => return Err(Error::Timeout(format!("stalled for {}s", stall.as_secs()))),
                Ok(Err(e)) => return Err(Error::Unreachable(format!("download interrupted ({e})"))),
                Ok(Ok(c)) => c,
            },
            _ = cancel.cancelled() => return Err(Error::Cancelled),
        };
        let Some(chunk) = chunk else { break };
        done += chunk.len() as u64;
        if size.is_some_and(|s| done > s) {
            drop(file);
            let _ = tokio::fs::remove_file(tmp).await;
            return Err(Error::Unavailable(
                "the server sent more bytes than the file has".into(),
            ));
        }
        file.write_all(&chunk).await.at(tmp)?;
        if let Some(tx) = &tx {
            // Hand chunks over about 1 MiB at a time: one wakeup per chunk costs more than the hashing.
            pending_bytes += chunk.len();
            pending.push(chunk);
            if pending_bytes >= HASH_BATCH {
                pending_bytes = 0;
                tx.send(std::mem::take(&mut pending))
                    .await
                    .map_err(|_| Error::Other("the download hasher stopped".into()))?;
            }
        }
        progress(done);
    }
    if let Some(tx) = tx
        && !pending.is_empty()
    {
        tx.send(pending)
            .await
            .map_err(|_| Error::Other("the download hasher stopped".into()))?;
    }
    file.flush().await.at(tmp)?;
    if fsync {
        file.get_ref().sync_all().await.at(tmp)?;
    }
    if let Some(s) = size.filter(|s| *s != done) {
        return Err(Error::Unavailable(format!(
            "short download: {done} of {s} bytes"
        )));
    }
    match lane {
        Some(lane) => lane
            .await
            .map_err(|e| Error::Other(e.to_string()))?
            .map(Some),
        None => Ok(None),
    }
}

/// Hash the first `prefix` bytes of `path`, then every chunk from `rx`, on a blocking thread.
async fn feed<B: AsRef<[u8]> + Send + 'static>(
    mut h: Hasher,
    path: std::path::PathBuf,
    prefix: u64,
    rx: Option<tokio::sync::mpsc::Receiver<Vec<B>>>,
) -> Result<String> {
    tokio::task::spawn_blocking(move || {
        if prefix > 0 {
            use std::io::Read;
            let mut f = std::fs::File::open(&path).at(&path)?.take(prefix);
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let n = f.read(&mut buf).at(&path)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
            }
        }
        if let Some(mut rx) = rx {
            while let Some(batch) = rx.blocking_recv() {
                for chunk in &batch {
                    h.update(chunk.as_ref());
                }
            }
        }
        Ok(h.hex())
    })
    .await
    .map_err(|e| Error::Other(e.to_string()))?
}
