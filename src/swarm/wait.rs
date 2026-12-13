//! Waiting on the engine: a file complete, or every file complete, failing on errors and stalls.
//! A stall is no new bytes for `stall` (not "no piece finished"), so a slow but live swarm keeps going.

use std::time::{Duration, Instant};

use librqbit::{ManagedTorrent, TorrentStatsState};
use tokio_util::sync::CancellationToken;

use crate::error::{Error, Result};
use crate::torrent::TorrentFile;

const POLL: Duration = Duration::from_millis(250);

/// Block until every file in `files` has all its bytes.
pub async fn files_complete(
    handle: &ManagedTorrent,
    files: &[&TorrentFile],
    stall: Duration,
    progress: &(dyn Fn(u64) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<()> {
    let mut last = (u64::MAX, Instant::now());
    loop {
        let stats = handle.stats();
        if let TorrentStatsState::Error = stats.state {
            return Err(Error::Unavailable(format!(
                "torrent error: {}",
                stats.error.unwrap_or_default()
            )));
        }
        let have = |f: &TorrentFile| {
            stats
                .file_progress
                .get(f.index)
                .copied()
                .unwrap_or(0)
                .min(f.size)
        };
        let done: u64 = files.iter().map(|f| have(f)).sum();
        progress(done);
        if files.iter().all(|f| have(f) >= f.size) {
            return Ok(());
        }
        if stats.progress_bytes != last.0 {
            last = (stats.progress_bytes, Instant::now());
        } else if last.1.elapsed() > stall {
            return Err(Error::Timeout(format!("stalled for {}s", stall.as_secs())));
        }
        tokio::select! {
            _ = tokio::time::sleep(POLL) => {}
            _ = cancel.cancelled() => return Err(Error::Cancelled),
        }
    }
}

pub async fn file_complete(
    handle: &ManagedTorrent,
    file: &TorrentFile,
    stall: Duration,
    progress: &(dyn Fn(u64) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<()> {
    files_complete(handle, &[file], stall, progress, cancel).await
}
