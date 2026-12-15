//! One file over HTTP (Hugging Face or a web seed) for `Downloader`: one resumable stream, or byte
//! ranges at once for a large fresh file when `PF_CONNECTIONS` asks for it.

use std::path::Path;
use std::time::Duration;

use super::Downloader;
use super::plan::PlannedFile;
use crate::error::Result;
use crate::hf::fetch::{Progress, fetch_hashed};
use crate::hf::ranged;
use crate::util::hash::{Fingerprint, Hasher};

impl Downloader {
    /// One HTTP download into `tmp`, hashed as it lands: over `PF_CONNECTIONS` range requests for a
    /// large file starting fresh, else one resumable stream.
    pub(super) async fn fetch(
        &self,
        make_request: impl Fn() -> reqwest::RequestBuilder,
        tmp: &Path,
        size: Option<u64>,
        stall: Duration,
        progress: Progress<'_>,
        hasher: Option<Hasher>,
    ) -> Result<Option<String>> {
        let (connections, cancel) = (self.config.connections, &self.cancel);
        // The caller flushes (`util::durable`) once it has given its download slot away.
        let fsync = false;
        let fresh = !tmp.exists();
        match size {
            Some(s) if fresh && ranged::splits(size, connections) => {
                let r = ranged::fetch_ranged(
                    make_request,
                    tmp,
                    s,
                    connections,
                    stall,
                    progress,
                    cancel,
                    hasher,
                    fsync,
                );
                r.await
            }
            _ => {
                fetch_hashed(
                    make_request,
                    tmp,
                    size,
                    stall,
                    progress,
                    cancel,
                    hasher,
                    fsync,
                )
                .await
            }
        }
    }
}

/// A hasher for the plan's fingerprint over a file of `size` bytes. A git blob id hashes its size first,
/// so without a known size there is none (the file is then hashed from disk).
pub(super) fn hasher_for(f: &PlannedFile, size: Option<u64>) -> Option<Hasher> {
    match (f.fingerprint.as_ref()?, size) {
        (fp @ Fingerprint::Sha256(_), _) => Some(fp.hasher(0)),
        (fp @ Fingerprint::GitSha1(_), Some(s)) => Some(fp.hasher(s)),
        (Fingerprint::GitSha1(_), None) => None,
    }
}
