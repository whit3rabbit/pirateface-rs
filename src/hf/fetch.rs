//! Resumable HTTP download of one file into a temp path. The caller verifies and places it.

use std::path::Path;
use std::time::Duration;

use reqwest::{RequestBuilder, StatusCode, header};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::error::{Error, IoContext, Result};

/// Progress callback: total bytes of this file on disk so far.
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
    if let Some(parent) = tmp.parent() {
        tokio::fs::create_dir_all(parent).await.at(parent)?;
    }
    let mut have = tokio::fs::metadata(tmp).await.map(|m| m.len()).unwrap_or(0);
    if size.is_some_and(|s| have > s) {
        have = 0;
    }
    if size == Some(have) && have > 0 {
        progress(have);
        return Ok(());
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
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(resumed)
        .truncate(!resumed)
        .open(tmp)
        .await
        .at(tmp)?;
    let mut done = if resumed { have } else { 0 };
    progress(done);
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
        progress(done);
    }
    file.flush().await.at(tmp)?;
    file.sync_all().await.at(tmp)?;
    if let Some(s) = size.filter(|s| *s != done) {
        return Err(Error::Unavailable(format!(
            "short download: {done} of {s} bytes"
        )));
    }
    Ok(())
}
