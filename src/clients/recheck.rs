//! A recheck that a cancel (Ctrl-C) can stop without leaving anything behind: the torrent pf added for
//! it, stopped and pointing at links to model files, leaves the client again.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::{Client, Recheck};
use crate::error::{Error, Result};

/// Rechecks in progress. A Ctrl-C waits for them to clean up instead of ending the process at once.
static IN_PROGRESS: AtomicUsize = AtomicUsize::new(0);

/// True while a recheck may still have a stopped torrent to remove.
pub fn cleanup_pending() -> bool {
    IN_PROGRESS.load(Ordering::SeqCst) > 0
}

struct Busy;

impl Busy {
    fn new() -> Self {
        IN_PROGRESS.fetch_add(1, Ordering::SeqCst);
        Busy
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        IN_PROGRESS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How long a cancelled recheck looks for its torrent: the add may land just after it was dropped.
const SETTLE: Duration = Duration::from_secs(3);

impl Client {
    /// `add_paused_and_recheck`, stopped by `cancel`. On cancel the torrent this call added is removed
    /// (its files stay) and the answer is `Error::Cancelled`; the caller clears its links as on any
    /// error. A torrent the client already had is never removed.
    pub async fn recheck_until(
        &self,
        data: &[u8],
        save_dir: &str,
        v1: &str,
        cancel: &CancellationToken,
    ) -> Result<Recheck> {
        let _busy = Busy::new();
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let had = self.has(v1).await?;
        let cancelled = tokio::select! {
            biased;
            _ = cancel.cancelled() => true,
            r = self.add_paused_and_recheck(data, save_dir, v1) => return r,
        };
        debug_assert!(cancelled);
        if !had {
            self.remove_added(v1).await;
        }
        Err(Error::Cancelled)
    }

    /// Remove the torrent a dropped recheck added, looking again for a moment in case the add was
    /// still on its way.
    async fn remove_added(&self, v1: &str) {
        let deadline = tokio::time::Instant::now() + SETTLE;
        loop {
            if let Ok(Some(t)) = self.find(&[v1]).await {
                let _ = self.remove(&t.hash).await;
                return;
            }
            if tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}
