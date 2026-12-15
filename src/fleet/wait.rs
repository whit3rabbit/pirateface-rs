//! Waiting for a plan's files, with the limits the Python client sets for Smart Seeding. A trickle (a
//! few KB/s on a multi-GB file) must not block the sequential plan loop for days: once a fetch has run
//! for `MIN_RATE_WINDOW`, an average below `MIN_RATE_BPS` counts as a stall, and the deadline exists so
//! a stuck swarm cannot hold the loop indefinitely.

use std::time::{Duration, Instant};

use librqbit::{ManagedTorrent, TorrentStatsState};

use crate::error::{Error, Result};
use crate::swarm::Arrivals;
use crate::torrent::TorrentFile;

pub const MIN_RATE_WINDOW: Duration = Duration::from_secs(5 * 60);
pub const MIN_RATE_BPS: f64 = 20.0 * 1024.0;
pub const DEADLINE: Duration = Duration::from_secs(12 * 3600);
const POLL: Duration = Duration::from_millis(250);

/// Why a fetch that is still running must stop now, or None. `got` is the bytes received since the
/// fetch started, `idle` how long no new byte arrived.
pub fn verdict(elapsed: Duration, got: u64, idle: Duration, stall: Duration) -> Option<String> {
    if idle > stall {
        return Some(format!("stalled for {:.0}s", stall.as_secs_f64()));
    }
    if elapsed > DEADLINE {
        return Some(deadline_passed());
    }
    let secs = elapsed.as_secs_f64();
    if elapsed > MIN_RATE_WINDOW && (got as f64) / secs < MIN_RATE_BPS {
        return Some(format!(
            "averaged {:.1} KiB/s over {:.0}s",
            got as f64 / secs / 1024.0,
            secs
        ));
    }
    None
}

/// The stall, rate and deadline clocks of one fetch. The stall and rate clocks run only while the
/// torrent is live: librqbit checks the files already on disk one torrent at a time, so a queued or
/// long check shows no progress for minutes and would otherwise be cut off as a stall, recording
/// complete files as partials (upstream #401). The deadline counts the check too.
#[derive(Debug, Clone)]
pub(super) struct Clocks {
    start: Instant,
    stall: Duration,
    /// When the torrent went live, and what has arrived since.
    live: Option<(Instant, Arrivals)>,
}

impl Clocks {
    pub(super) fn new(start: Instant, stall: Duration) -> Self {
        Clocks {
            start,
            stall,
            live: None,
        }
    }

    /// One poll: `checking` while librqbit checks files on disk, else its verified and live fetched
    /// byte counts. Why the fetch must stop now, or None.
    pub(super) fn tick(
        &mut self,
        checking: bool,
        progress: u64,
        fetched: Option<u64>,
        now: Instant,
    ) -> Option<String> {
        if checking {
            self.live = None; // a re-check starts the clocks again
        } else {
            let (since, arrivals) = self
                .live
                .get_or_insert_with(|| (now, Arrivals::from_counts(progress, fetched, now)));
            arrivals.see_counts(progress, fetched, now);
            let why = verdict(
                now.saturating_duration_since(*since),
                arrivals.got(),
                arrivals.idle(now),
                self.stall,
            );
            if why.is_some() {
                return why;
            }
        }
        (now.saturating_duration_since(self.start) > DEADLINE).then(deadline_passed)
    }
}

fn deadline_passed() -> String {
    format!(
        "exceeded a {:.1} h deadline",
        DEADLINE.as_secs_f64() / 3600.0
    )
}

/// Block until every file in `files` has all its bytes. `progress(done, files_done)` sees each poll.
pub async fn files(
    handle: &ManagedTorrent,
    files: &[&TorrentFile],
    stall: Duration,
    progress: &(dyn Fn(u64, usize) + Send + Sync),
) -> Result<()> {
    let mut clocks = Clocks::new(Instant::now(), stall);
    loop {
        let stats = handle.stats();
        let have = |f: &TorrentFile| {
            stats
                .file_progress
                .get(f.index)
                .copied()
                .unwrap_or(0)
                .min(f.size)
        };
        let done: u64 = files.iter().map(|f| have(f)).sum();
        let files_done = files.iter().filter(|f| have(f) >= f.size).count();
        progress(done, files_done);
        if files_done == files.len() {
            return Ok(());
        }
        if let TorrentStatsState::Error = stats.state {
            return Err(Error::Unavailable(format!(
                "torrent error: {}",
                stats.error.unwrap_or_default()
            )));
        }
        let checking = matches!(stats.state, TorrentStatsState::Initializing { .. });
        let fetched = stats.live.as_ref().map(|l| l.snapshot.fetched_bytes);
        if let Some(why) = clocks.tick(checking, stats.progress_bytes, fetched, Instant::now()) {
            return Err(Error::Timeout(why));
        }
        tokio::time::sleep(POLL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: fn(u64) -> Duration = Duration::from_secs;

    #[test]
    fn limits_match_the_python_client() {
        let stall = S(60);
        assert_eq!(verdict(S(10), 0, S(5), stall), None);
        assert_eq!(
            verdict(S(100), 0, S(61), stall).as_deref(),
            Some("stalled for 60s")
        );
        // Under 20 KiB/s only counts once five minutes have passed.
        assert_eq!(verdict(S(299), 1, S(0), stall), None);
        assert_eq!(
            verdict(S(400), 400 * 1024, S(0), stall).as_deref(),
            Some("averaged 1.0 KiB/s over 400s")
        );
        assert_eq!(verdict(S(400), 400 * 21 * 1024, S(0), stall), None);
        assert_eq!(
            verdict(S(12 * 3600 + 1), u64::MAX / 2, S(0), stall).as_deref(),
            Some("exceeded a 12.0 h deadline")
        );
    }

    #[test]
    fn a_check_of_files_on_disk_is_not_a_stall() {
        let t0 = Instant::now();
        let mut c = Clocks::new(t0, S(60));
        // Queued behind another torrent's check, then checking: no progress for ten minutes.
        assert_eq!(c.tick(true, 0, None, t0 + S(600)), None);
        // Live: the stall and rate clocks start now, not at t0.
        assert_eq!(c.tick(false, 0, Some(0), t0 + S(601)), None);
        assert_eq!(c.tick(false, 0, Some(0), t0 + S(650)), None);
        assert_eq!(
            c.tick(false, 0, Some(0), t0 + S(662)).as_deref(),
            Some("stalled for 60s")
        );
        // A re-check resets them again; the deadline still counts from the start.
        assert_eq!(c.tick(true, 0, None, t0 + S(700)), None);
        assert_eq!(c.tick(false, 0, Some(0), t0 + S(701)), None);
        assert_eq!(
            c.tick(true, 0, None, t0 + DEADLINE + S(1)).as_deref(),
            Some("exceeded a 12.0 h deadline")
        );
    }
}
