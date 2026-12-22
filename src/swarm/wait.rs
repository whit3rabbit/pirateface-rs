//! Waiting on the engine: a file complete, or every file complete, failing on errors and stalls.
//! A stall is no new bytes for `stall` (not "no piece finished"), so a slow but live swarm keeps going.

use std::time::{Duration, Instant};

use librqbit::{ManagedTorrent, TorrentStats, TorrentStatsState};
use tokio_util::sync::CancellationToken;

use crate::error::{Error, Result};
use crate::torrent::TorrentFile;

const POLL: Duration = Duration::from_millis(250);

/// Below this a swarm is left for Hugging Face: a peer sending a few KB/s would otherwise hold a file
/// for as long as its pieces take, since every byte resets the stall clock. A small file waits for
/// whole pieces (often 4 to 16 MiB) it shares with its neighbours. Smart Seeding's limit.
const MIN_RATE_BPS: u32 = 20 * 1024;

/// The slowest rate worth waiting for. Under a download cap (0 = none) that low, half the cap: the
/// user's own limit is not the swarm's fault.
pub fn min_rate(download_cap: u32) -> u32 {
    match download_cap {
        0 => MIN_RATE_BPS,
        cap => MIN_RATE_BPS.min(cap / 2),
    }
}

/// The rate over each `window` in turn, so a swarm that was fast and then died is noticed as soon as
/// one that never was.
struct RateWindow {
    since: Instant,
    got: u64,
}

impl RateWindow {
    /// Why the fetch is too slow, once a whole window averaged under `min` bytes a second.
    fn too_slow(&mut self, got: u64, window: Duration, min: u32, now: Instant) -> Option<String> {
        let elapsed = now.saturating_duration_since(self.since);
        if elapsed <= window {
            return None;
        }
        let secs = elapsed.as_secs_f64();
        let rate = got.saturating_sub(self.got) as f64 / secs;
        *self = RateWindow { since: now, got };
        (rate < f64::from(min))
            .then(|| format!("averaged {:.1} KiB/s over {secs:.0}s", rate / 1024.0))
    }
}

/// Block until every file in `files` has all its bytes. With `min_rate` (bytes a second), a `stall`
/// long window slower than that is a failure too.
pub async fn files_complete(
    handle: &ManagedTorrent,
    files: &[&TorrentFile],
    stall: Duration,
    min_rate: Option<u32>,
    progress: &(dyn Fn(u64) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<()> {
    let mut arrivals: Option<Arrivals> = None;
    let mut window: Option<RateWindow> = None;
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
        if let TorrentStatsState::Initializing { .. } = stats.state {
            window = None; // checking files on disk: nothing is meant to arrive
        } else if let Some(min) = min_rate {
            let got = a.got();
            let w = window.get_or_insert(RateWindow { since: now, got });
            if let Some(why) = w.too_slow(got, stall, min, now) {
                return Err(Error::Timeout(why));
            }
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
    min_rate: Option<u32>,
    progress: &(dyn Fn(u64) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<()> {
    files_complete(handle, &[file], stall, min_rate, progress, cancel).await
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
    fn a_trickle_is_too_slow_but_a_working_swarm_is_not() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let (window, min) = (s(60), min_rate(0));
        let fresh = || RateWindow { since: t0, got: 0 };
        // 5 KiB/s: left once the first window is over, never before.
        assert_eq!(fresh().too_slow(300 << 10, window, min, t0 + s(60)), None);
        assert_eq!(
            fresh()
                .too_slow(305 << 10, window, min, t0 + s(61))
                .as_deref(),
            Some("averaged 5.0 KiB/s over 61s")
        );
        // Fast for a window, then a trickle: the first window's bytes do not carry it.
        let mut w = fresh();
        assert_eq!(w.too_slow(1 << 30, window, min, t0 + s(61)), None);
        let trickle = (1 << 30) + (61 << 10);
        assert_eq!(
            w.too_slow(trickle, window, min, t0 + s(122)).as_deref(),
            Some("averaged 1.0 KiB/s over 61s")
        );
    }

    #[test]
    fn a_download_cap_lowers_the_limit() {
        assert_eq!(min_rate(0), 20 * 1024);
        assert_eq!(min_rate(5_000_000), 20 * 1024);
        assert_eq!(min_rate(10_000), 5_000);
    }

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
