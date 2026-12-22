//! One file through the source order, verified before it is placed.

use std::path::Path;
use std::time::Duration;

use super::context::SwarmContext;
use super::events::{Event, Source};
use super::http::hasher_for;
use super::plan::{Plan, PlanSource, PlannedFile};
use super::{Downloader, FileOutcome};
use crate::error::{Error, Result};
use crate::hf::{Placement, RepoCache};
use crate::torrent::{TorrentFile, TorrentMeta};
use crate::util::hash::{Fingerprint, verify_file};

/// How often a download waiting on another writer of the same blob checks again.
const LOCK_POLL: Duration = Duration::from_millis(200);

impl Downloader {
    /// Hugging Face is the source after the swarm, so giving up on a poor swarm costs nothing.
    fn hf_follows_swarm(&self, plan: &Plan) -> bool {
        plan.hf_can_serve() && !self.config.hf_first
    }

    /// Nobody seeds the repo and Hugging Face has it. Python need not skip: its web seed sends bytes
    /// next to the peers, while here every file would wait out the stall limit first.
    pub(super) fn skips_swarm(&self, plan: &Plan, ctx: &SwarmContext) -> bool {
        cfg!(feature = "torrent")
            && self.config.use_swarm
            && ctx.seeders == Some(0)
            && self.hf_follows_swarm(plan)
    }

    fn order(
        &self,
        plan: &Plan,
        f: &PlannedFile,
        ctx: Option<&SwarmContext>,
        tf: Option<&TorrentFile>,
    ) -> Vec<Source> {
        let swarm = tf.is_some()
            && cfg!(feature = "torrent")
            && self.config.use_swarm
            && !ctx.is_some_and(|c| self.skips_swarm(plan, c))
            && (f.fingerprint.is_some() || plan.source == PlanSource::IndexStandIn);
        // A web seed has no piece hashes we check, so it needs a fingerprint to compare against.
        let webseed =
            tf.is_some() && f.fingerprint.is_some() && ctx.is_some_and(|c| !c.web_seeds.is_empty());
        let hf = plan.hf_can_serve();
        let mut order = Vec::new();
        if self.config.hf_first && hf {
            order.push(Source::HuggingFace);
        }
        if swarm {
            order.push(Source::Swarm);
        }
        if webseed {
            order.push(Source::WebSeed);
        }
        if hf && !self.config.hf_first {
            order.push(Source::HuggingFace);
        }
        order
    }

    /// The file as already placed for this commit (or its blob, under another path), as a cache hit.
    fn cached(
        &self,
        plan: &Plan,
        place: &Placement,
        f: &PlannedFile,
        etag: &str,
    ) -> Result<Option<FileOutcome>> {
        let local = match place.existing(&plan.commit, &f.path, etag, f.size) {
            Some(l) => l,
            None => match place.reuse_blob(&plan.commit, &f.path, etag, f.size)? {
                Some(l) => l,
                None => return Ok(None),
            },
        };
        let size = std::fs::metadata(&local).map(|m| m.len()).unwrap_or(0);
        (self.events)(Event::FileDone {
            path: f.path.clone(),
            source: Source::Cached,
            size,
        });
        Ok(Some(FileOutcome {
            path: f.path.clone(),
            local,
            source: Source::Cached,
            size,
        }))
    }

    /// Poll an advisory lock so a cancel is seen while another task or process holds it.
    async fn wait_lock(&self, file: std::fs::File, lock_path: &Path) -> Result<std::fs::File> {
        use fs4::{FileExt, TryLockError};
        loop {
            match FileExt::try_lock(&file) {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(e)) => {
                    return Err(Error::io(lock_path, e));
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(LOCK_POLL) => {}
                _ = self.cancel.cancelled() => return Err(Error::Cancelled),
            }
        }
    }

    async fn lock_blob(&self, cache: &RepoCache, etag: &str) -> Result<std::fs::File> {
        let file = cache.open_blob_lock(etag)?;
        self.wait_lock(file, &cache.blob_lock_path(etag)).await
    }

    async fn lock_local(&self, dir: &Path, path: &str) -> Result<std::fs::File> {
        let file = Placement::open_local_lock(dir, path)?;
        self.wait_lock(file, &Placement::local_lock_path(dir, path))
            .await
    }

    pub(crate) async fn fetch_file(
        &self,
        plan: &Plan,
        ctx: Option<&SwarmContext>,
        place: &Placement,
        f: PlannedFile,
        slots: &tokio::sync::Semaphore,
    ) -> Result<FileOutcome> {
        let etag = f.etag(&plan.commit);
        if let Some(done) = self.cached(plan, place, &f, &etag)? {
            return Ok(done);
        }
        // One of the request's download slots, held until the bytes are checked.
        let slot = slots
            .acquire()
            .await
            .map_err(|e| Error::Other(e.to_string()))?;
        // Held until this function returns: fetch, verify and commit happen under it.
        let _blob_lock = match place {
            Placement::Cache(c) => self.lock_blob(c, &etag).await?,
            Placement::Local(dir) => self.lock_local(dir, &f.path).await?,
        };
        // Whoever held the lock before may have placed this blob already.
        if let Some(done) = self.cached(plan, place, &f, &etag)? {
            return Ok(done);
        }
        let tf = ctx.and_then(|c| c.file_for(&f, &plan.commit));
        let order = self.order(plan, &f, ctx, tf);
        if order.is_empty() {
            return Err(Error::Unavailable(format!(
                "{}: no source can serve this file",
                f.path
            )));
        }
        let stall = if plan.hf_can_serve() {
            self.config.stall_timeout
        } else {
            self.config.pf_only_stall_timeout
        };
        let tmp = place.incomplete(&f.path, &etag);
        let mut last = Error::Unavailable(format!("{}: no source served it", f.path));
        for source in order {
            (self.events)(Event::FileStart {
                path: f.path.clone(),
                size: f.size,
                source,
            });
            let attempt = self
                .try_source(source, plan, &f, ctx, tf, &tmp, stall)
                .await;
            match attempt {
                Ok(()) => {
                    // Waiting for the drive needs no slot: the next file starts downloading now.
                    // Only where flushes are grouped (`util::durable`): without that, more full
                    // flushes at once measured slower on macOS, and other systems are unmeasured.
                    if cfg!(target_vendor = "apple") {
                        drop(slot);
                    }
                    // A swarm file was flushed as it was copied (`atomic::copy_with`).
                    if source != Source::Swarm && !self.config.no_fsync {
                        self.durable.sync(&tmp).await?;
                    }
                    let local = place.commit(&tmp, &plan.commit, &f.path, &etag)?;
                    let size = std::fs::metadata(&local).map(|m| m.len()).unwrap_or(0);
                    (self.events)(Event::FileDone {
                        path: f.path.clone(),
                        source,
                        size,
                    });
                    return Ok(FileOutcome {
                        path: f.path,
                        local,
                        source,
                        size,
                    });
                }
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => {
                    (self.events)(Event::Fallback {
                        path: f.path.clone(),
                        from: source,
                        reason: e.to_string(),
                    });
                    last = e;
                }
            }
        }
        Err(last)
    }

    #[allow(clippy::too_many_arguments)]
    async fn try_source(
        &self,
        source: Source,
        plan: &Plan,
        f: &PlannedFile,
        ctx: Option<&SwarmContext>,
        tf: Option<&TorrentFile>,
        tmp: &Path,
        stall: Duration,
    ) -> Result<()> {
        let events = self.events.clone();
        let path = f.path.clone();
        let size = f.size;
        let progress = move |done: u64| {
            events(Event::Progress {
                path: path.clone(),
                done,
                size,
            })
        };
        match (source, ctx, tf) {
            (Source::HuggingFace, _, _) => {
                let url = self.hf.file_url(&plan.repo, &plan.commit, &f.path);
                let hf = self.hf.clone();
                let digest = self
                    .fetch(
                        || hf.authed(hf.http().get(&url), &url),
                        tmp,
                        f.size,
                        stall,
                        &progress,
                        hasher_for(f, f.size),
                    )
                    .await?;
                self.verified(tmp, f, digest).await
            }
            (Source::WebSeed, Some(ctx), Some(tf)) => {
                let mut last = Error::Unavailable("no web seed".into());
                for base in &ctx.web_seeds {
                    let url = TorrentMeta::web_seed_url(base, &ctx.meta, tf);
                    let client = self.webseed.clone();
                    match self
                        .fetch(
                            || client.get(&url),
                            tmp,
                            Some(tf.size),
                            stall,
                            &progress,
                            hasher_for(f, Some(tf.size)),
                        )
                        .await
                    {
                        Ok(digest) => return self.verified(tmp, f, digest).await,
                        Err(Error::Cancelled) => return Err(Error::Cancelled),
                        Err(e) => {
                            // Clear any partial web-seed bytes so a fallback never resumes onto them.
                            let _ = std::fs::remove_file(tmp);
                            last = e;
                        }
                    }
                }
                Err(last)
            }
            #[cfg(feature = "torrent")]
            (Source::Swarm, Some(ctx), Some(tf)) => {
                let swarm = self.swarm().await?;
                let src = swarm
                    .fetch_or_leave(
                        ctx,
                        tf,
                        stall,
                        self.hf_follows_swarm(plan),
                        &progress,
                        &self.cancel,
                    )
                    .await?;
                self.copy_checked(&src, tmp, f, plan.source == PlanSource::IndexStandIn)
                    .await
            }
            _ => Err(Error::Unavailable(format!(
                "{} cannot serve {}",
                source.label(),
                f.path
            ))),
        }
    }

    /// Check a download hashed in the same pass against the plan's fingerprint; without that digest,
    /// hash the file from disk. A mismatch deletes it.
    async fn verified(&self, tmp: &Path, f: &PlannedFile, digest: Option<String>) -> Result<()> {
        let (Some(digest), Some(fp)) = (digest, f.fingerprint.as_ref()) else {
            return self.check(tmp, f).await;
        };
        if digest != fp.hex() {
            let _ = std::fs::remove_file(tmp);
            return Err(mismatch(f));
        }
        Ok(())
    }

    /// Hash a downloaded temp file against the plan's fingerprint; a mismatch deletes it.
    async fn check(&self, tmp: &Path, f: &PlannedFile) -> Result<()> {
        let Some(fp) = f.fingerprint.clone() else {
            return Err(Error::Unavailable(format!(
                "{}: no fingerprint to check these bytes against",
                f.path
            )));
        };
        let owned = tmp.to_path_buf();
        let ok = tokio::task::spawn_blocking(move || verify_file(&owned, &fp))
            .await
            .map_err(|e| Error::Other(e.to_string()))??;
        if !ok {
            let _ = std::fs::remove_file(tmp);
            return Err(mismatch(f));
        }
        Ok(())
    }

    /// Copy a completed swarm file to the temp path, hashing on the way (one read instead of two).
    /// Without a fingerprint (cached-index plans only) libtorrent-style piece hashes were the check.
    #[cfg_attr(not(feature = "torrent"), allow(dead_code))]
    async fn copy_checked(
        &self,
        src: &Path,
        tmp: &Path,
        f: &PlannedFile,
        allow_unfingerprinted: bool,
    ) -> Result<()> {
        let (src, dest, fp, name) = (
            src.to_path_buf(),
            tmp.to_path_buf(),
            f.fingerprint.clone(),
            f.path.clone(),
        );
        tokio::task::spawn_blocking(move || {
            let size = std::fs::metadata(&src)
                .map_err(|e| Error::io(&src, e))?
                .len();
            let mut hasher = fp.as_ref().map(|fp: &Fingerprint| fp.hasher(size));
            crate::util::atomic::copy_with(&src, &dest, |chunk| {
                if let Some(h) = hasher.as_mut() {
                    h.update(chunk);
                }
            })?;
            let (Some(fp), Some(h)) = (fp, hasher) else {
                if allow_unfingerprinted {
                    return Ok(());
                }
                let _ = std::fs::remove_file(&dest);
                return Err(Error::Unavailable(format!(
                    "{name}: no fingerprint to check these bytes against"
                )));
            };
            let actual = h.hex();
            if actual != fp.hex() {
                let _ = std::fs::remove_file(&dest);
                return Err(Error::Verify {
                    path: name,
                    expected: fp.hex().into(),
                    actual,
                });
            }
            Ok(())
        })
        .await
        .map_err(|e| Error::Other(e.to_string()))?
    }
}

fn mismatch(f: &PlannedFile) -> Error {
    Error::Verify {
        path: f.path.clone(),
        expected: "Hugging Face's fingerprint".into(),
        actual: "different bytes".into(),
    }
}

#[cfg(all(test, feature = "torrent"))]
#[path = "file_tests.rs"]
mod tests;
