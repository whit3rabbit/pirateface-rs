//! Waiting on the engine: a file complete, or every file complete, failing on errors and stalls.
//! A stall is no new bytes for `stall` (not "no piece finished"), so a slow but live swarm keeps going.

use std::time::{Duration, Instant};

use librqbit::{ManagedTorrent, TorrentStats, TorrentStatsState};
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
    let mut arrivals: Option<Arrivals> = None;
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
        let now = Instant::now();
        let a = arrivals.get_or_insert_with(|| Arrivals::new(&stats, now));
        a.see(&stats, now);
        if a.idle(now) > stall {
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

/// Bytes arriving from the swarm, for stall and rate checks. librqbit's `progress_bytes` moves only
/// when a whole piece is verified, so on its own a slow swarm with big pieces looks stalled while data
/// is still coming in. Python resets on libtorrent's total_payload_download; librqbit's counterpart is
/// the live `fetched_bytes`, which starts again at 0 when the torrent goes live again.
///
/// Fetched bytes are counted before their piece is hashed, so a peer sending bad data would keep a
/// fetch alive forever: at most `UNVERIFIED_SLACK` of them count between two verified pieces.
#[derive(Debug, Clone)]
pub(crate) struct Arrivals {
    /// Last poll's verified bytes and live fetched count (None while the torrent is not live).
    last: (u64, Option<u64>),
    changed: Instant,
    verified: u64,
    fetched: u64,
    /// Fetched bytes seen since `progress_bytes` last grew.
    unverified: u64,
}

/// Unverified bytes credited between two verified pieces: several of the largest common piece sizes
/// (16 MiB) in flight at once, far more than an honest swarm holds unverified.
const UNVERIFIED_SLACK: u64 = 256 << 20;

impl Arrivals {
    pub(crate) fn new(stats: &TorrentStats, now: Instant) -> Self {
        Self::from_counts(stats.progress_bytes, fetched(stats), now)
    }

    pub(crate) fn from_counts(progress: u64, fetched: Option<u64>, now: Instant) -> Self {
        Arrivals {
            last: (progress, fetched),
            changed: now,
            verified: 0,
            fetched: 0,
            unverified: 0,
        }
    }

    pub(crate) fn see(&mut self, stats: &TorrentStats, now: Instant) {
        self.see_counts(stats.progress_bytes, fetched(stats), now);
    }

    pub(crate) fn see_counts(&mut self, progress: u64, fetched: Option<u64>, now: Instant) {
        let grew = progress.saturating_sub(self.last.0);
        // Each live state counts from 0: after a poll that saw none, all of its count is new. A
        // smaller count means it was rebuilt between two polls. Not live: nothing arrived.
        let new = match (self.last.1, fetched) {
            (Some(was), Some(now)) => now.checked_sub(was).unwrap_or(now),
            (None, Some(now)) => now,
            (_, None) => 0,
        };
        self.last = (progress, fetched);
        if grew > 0 {
            self.verified += grew;
            self.unverified = 0;
            self.changed = now;
        }
        let credited = new.min(UNVERIFIED_SLACK.saturating_sub(self.unverified));
        self.unverified = self.unverified.saturating_add(new);
        if credited > 0 {
            self.fetched += credited;
            self.changed = now;
        }
    }

    /// How long no new byte has arrived.
    pub(crate) fn idle(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.changed)
    }

    /// Bytes received since the first poll.
    pub(crate) fn got(&self) -> u64 {
        self.verified.max(self.fetched)
    }
}

fn fetched(stats: &TorrentStats) -> Option<u64> {
    stats.live.as_ref().map(|l| l.snapshot.fetched_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn received_bytes_count_before_a_piece_is_verified() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut a = Arrivals::from_counts(0, Some(0), t0);
        // Chunks arrive but no piece is verified yet: not a stall.
        a.see_counts(0, Some(16_384), t0 + s(50));
        assert_eq!(a.idle(t0 + s(60)), s(10));
        assert_eq!(a.got(), 16_384);
        // Nothing new: idle keeps growing.
        a.see_counts(0, Some(16_384), t0 + s(100));
        assert_eq!(a.idle(t0 + s(100)), s(50));
        // The live state restarted and counts from 0: the new bytes still count.
        a.see_counts(4 << 20, Some(1_000), t0 + s(110));
        assert_eq!(a.got(), 4 << 20);
        assert_eq!(a.idle(t0 + s(110)), s(0));
    }

    #[test]
    fn a_dropped_live_count_is_not_an_arrival() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut a = Arrivals::from_counts(0, Some(5_000), t0);
        // The live state goes away and comes back at 0: nothing arrived.
        a.see_counts(0, None, t0 + s(10));
        a.see_counts(0, Some(0), t0 + s(20));
        assert_eq!(a.idle(t0 + s(20)), s(20));
        assert_eq!(a.got(), 0);
    }

    #[test]
    fn a_new_live_state_counts_in_full() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut a = Arrivals::from_counts(0, Some(5_000), t0);
        // Rebuilt and already past the old count by the next poll: all 8_000 are new, not 3_000.
        a.see_counts(0, None, t0 + s(10));
        a.see_counts(0, Some(8_000), t0 + s(20));
        assert_eq!(a.got(), 8_000);
        assert_eq!(a.idle(t0 + s(20)), s(0));
    }

    #[test]
    fn bytes_that_never_verify_stop_counting() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut a = Arrivals::from_counts(0, Some(0), t0);
        a.see_counts(0, Some(UNVERIFIED_SLACK), t0 + s(10));
        assert_eq!(a.idle(t0 + s(10)), s(0));
        // More bad data, still no verified piece: the stall timer runs on.
        a.see_counts(0, Some(UNVERIFIED_SLACK + (64 << 20)), t0 + s(20));
        assert_eq!(a.idle(t0 + s(20)), s(10));
        assert_eq!(a.got(), UNVERIFIED_SLACK);
        // A piece verifies: arrivals count again.
        a.see_counts(16 << 20, Some(UNVERIFIED_SLACK + (80 << 20)), t0 + s(30));
        assert_eq!(a.idle(t0 + s(30)), s(0));
        assert_eq!(a.got(), UNVERIFIED_SLACK + (16 << 20));
    }
}
