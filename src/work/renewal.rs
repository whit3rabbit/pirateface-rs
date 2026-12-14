//! The lease heartbeat: renews every 10 s from its own task, so a long stream never lets the lease lapse
//! and the stream's reads never wait on the HTTPS call, and reports bytes for the rescue board. A lost
//! lease stops the job at the next read. A site that cannot be reached is not a lost lease: renewals
//! keep trying until the outage passes 300 s, half the site's 10-minute lapse.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;

use super::errors::{WorkError, WorkResult};
use super::job::said;
use super::site;
use crate::api::SiteClient;

pub const RENEW_SECONDS: u64 = 10;
pub const RENEW_UNREACHABLE_SECONDS: u64 = 300;

/// The grace window around unanswered renewals: opens on the first, is not moved by later ones, and
/// closes on a 200.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GraceWindow {
    since: Option<Instant>,
}

impl GraceWindow {
    pub fn unanswered(self, now: Instant) -> Self {
        GraceWindow {
            since: self.since.or(Some(now)),
        }
    }

    pub fn expired(&self, now: Instant) -> bool {
        self.since.is_some_and(|s| {
            now.saturating_duration_since(s) > Duration::from_secs(RENEW_UNREACHABLE_SECONDS)
        })
    }
}

struct Inner {
    site: Arc<SiteClient>,
    key: String,
    id: String,
    total: u64,
    name: Option<String>,
    done: AtomicU64,
    failed: Mutex<Option<WorkError>>,
    grace: Mutex<GraceWindow>,
}

impl Inner {
    async fn renew(&self, strict: bool) -> WorkResult<u16> {
        let done = self.done.load(Ordering::Relaxed);
        let (status, body) = site::renew(
            &self.site,
            &self.key,
            &self.id,
            Some((done, self.total)),
            self.name.as_deref(),
        )
        .await;
        let mut grace = self
            .grace
            .lock()
            .map_err(|_| WorkError::Local("lease state poisoned".into()))?;
        if status == 200 {
            *grace = GraceWindow::default();
            return Ok(status);
        }
        // An unanswered renewal is never a lost lease; the timer (not strict) also rides out answers
        // that only mean "ask again", so a direct call never streams on a lease the site never confirmed.
        if status == 0 || (!strict && site::transient(status)) {
            let now = Instant::now();
            *grace = grace.unanswered(now);
            if grace.expired(now) {
                let minutes = RENEW_UNREACHABLE_SECONDS / 60;
                return Err(WorkError::LeaseLost(if status == 0 {
                    format!("the site has been unreachable for {minutes} minutes")
                } else {
                    format!(
                        "the lease could not be renewed for {minutes} minutes (last answer: {status})"
                    )
                }));
            }
            return Ok(status);
        }
        // A direct renewal that only got "ask again" (429, 5xx, a redirect) has not lost the lease:
        // stop here without streaming or submitting, and keep the saved lease and checkpoint so the
        // loop resumes this job after its pause instead of giving it back.
        if strict && site::transient(status) {
            return Err(WorkError::Unreachable(format!(
                "the site did not renew the lease ({status}): {}",
                said(body.as_ref(), "try again later")
            )));
        }
        Err(WorkError::LeaseLost(format!(
            "lease lost ({status}): {}",
            said(body.as_ref(), "request failed")
        )))
    }
}

pub struct Lease {
    inner: Arc<Inner>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Lease {
    pub fn new(site: Arc<SiteClient>, key: &str, id: &str, total: u64, name: Option<&str>) -> Self {
        Lease {
            inner: Arc::new(Inner {
                site,
                key: key.to_owned(),
                id: id.to_owned(),
                total,
                name: name.map(str::to_owned),
                done: AtomicU64::new(0),
                failed: Mutex::new(None),
                grace: Mutex::new(GraceWindow::default()),
            }),
            task: Mutex::new(None),
        }
    }

    /// Renew now (the build does once at each end of the job). Returns the status; an error is a lost lease.
    pub async fn renew(&self) -> WorkResult<u16> {
        self.inner.renew(true).await
    }

    /// Count delivered bytes; a lease the heartbeat lost stops the job here.
    pub fn note(&self, n: u64) -> WorkResult<()> {
        self.inner.done.fetch_add(n, Ordering::Relaxed);
        match self.inner.failed.lock() {
            Ok(f) => f.clone().map_or(Ok(()), Err),
            Err(_) => Err(WorkError::Local("lease state poisoned".into())),
        }
    }

    pub fn done(&self) -> u64 {
        self.inner.done.load(Ordering::Relaxed)
    }

    /// Start the heartbeat. Only once per lease; it runs until `stop` or a lost lease.
    pub fn start(&self) {
        let inner = self.inner.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(RENEW_SECONDS)).await;
                if let Err(e) = inner.renew(false).await {
                    if let Ok(mut f) = inner.failed.lock() {
                        *f = Some(e);
                    }
                    return;
                }
            }
        });
        if let Ok(mut t) = self.task.lock()
            && let Some(old) = t.replace(task)
        {
            old.abort();
        }
    }

    pub fn stop(&self) {
        if let Some(t) = self.task.lock().ok().and_then(|mut t| t.take()) {
            t.abort();
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grace_opens_once_and_expires_after_five_minutes() {
        let t0 = Instant::now();
        let g = GraceWindow::default().unanswered(t0);
        let g = g.unanswered(t0 + Duration::from_secs(200));
        assert!(!g.expired(t0 + Duration::from_secs(300)));
        assert!(g.expired(t0 + Duration::from_secs(301)));
        assert!(!GraceWindow::default().expired(t0 + Duration::from_secs(1000)));
    }
}
