//! Make finished downloads durable before they are renamed into place, cheaply when there are many.
//!
//! On Apple systems the only flush std offers (`sync_all`, F_FULLFSYNC) makes the drive empty its write
//! cache: about 4 ms on an SSD, and calls made at once do not share one. So each file gets a plain
//! fsync(2), which hands its bytes to the drive, and then waits for one full flush that began after
//! that. A drive empties its whole cache at once, so one flush covers every file handed over before it
//! began (git's `core.fsyncMethod=batch` works the same way). Files on different devices never share
//! a flush. Elsewhere `sync_all` is already a plain fsync and the filesystem groups concurrent ones.

use std::fs::File;
use std::io;
use std::path::Path;

use crate::error::{IoContext, Result};

/// Shared by every download of one `Downloader`.
#[derive(Default)]
pub struct Durable {
    #[cfg(target_vendor = "apple")]
    devices: std::sync::Mutex<std::collections::HashMap<u64, std::sync::Arc<Group>>>,
}

impl Durable {
    /// Return once the bytes of the file at `path` are stored on its drive.
    pub async fn sync(&self, path: &Path) -> Result<()> {
        let owned = path.to_path_buf();
        let file = blocking(move || {
            // Opened for writing: Windows refuses to flush a read-only handle.
            let file = std::fs::OpenOptions::new().write(true).open(&owned)?;
            hand_over(&file)?;
            Ok(file)
        })
        .await
        .at(path)?;
        self.settle(file).await.at(path)
    }

    #[cfg(target_vendor = "apple")]
    async fn settle(&self, file: File) -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let device = file.metadata()?.dev();
        let group = {
            let mut devices = self.devices.lock().unwrap_or_else(|e| e.into_inner());
            devices.entry(device).or_default().clone()
        };
        group.flush(move || file.sync_all()).await
    }

    #[cfg(not(target_vendor = "apple"))]
    async fn settle(&self, _file: File) -> io::Result<()> {
        Ok(()) // `hand_over` was the whole flush
    }
}

/// Hand a file's bytes to the drive. On Apple systems they may still sit in the drive's write cache.
#[cfg(target_vendor = "apple")]
fn hand_over(file: &File) -> io::Result<()> {
    rustix::fs::fsync(file).map_err(io::Error::from)
}

#[cfg(not(target_vendor = "apple"))]
fn hand_over(file: &File) -> io::Result<()> {
    file.sync_all()
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(io::Error::other)?
}

/// How long a full flush waits for more files before it begins. A flush stalls file creates and
/// renames on the volume while it runs, so fewer and fuller ones are faster: 500 small files took
/// 0.42 s with no wait, 0.27 s with 5 ms and 0.38 s with 20 ms (docs/BENCHMARKS.md).
#[cfg(any(target_vendor = "apple", test))]
const LINGER: std::time::Duration = std::time::Duration::from_millis(5);

/// Full flushes of one device, one at a time, each shared by every caller it covers.
#[cfg(any(target_vendor = "apple", test))]
#[derive(Default)]
struct Group {
    /// Full flushes begun so far.
    begun: std::sync::atomic::AtomicU64,
    /// The number (in `begun`) of the latest full flush that succeeded. Locked while one runs.
    done: tokio::sync::Mutex<u64>,
}

#[cfg(any(target_vendor = "apple", test))]
impl Group {
    /// Return once a full flush that began after this call has succeeded, running `full` for it
    /// unless another caller's flush already did. The caller's bytes must be with the drive already.
    async fn flush(
        &self,
        full: impl FnOnce() -> io::Result<()> + Send + 'static,
    ) -> io::Result<()> {
        use std::sync::atomic::Ordering;
        // A flush numbered above this began after this line, so it covers the caller. One already
        // running may have started before the caller's bytes reached the drive: it does not count.
        let ticket = self.begun.load(Ordering::SeqCst);
        let mut done = self.done.lock().await;
        if *done > ticket {
            return Ok(());
        }
        // Wait a moment first: callers that arrive meanwhile hold an older ticket and share this flush.
        tokio::time::sleep(LINGER).await;
        let number = self.begun.fetch_add(1, Ordering::SeqCst) + 1;
        // A failed flush leaves `done` alone, so nobody waiting is told their bytes are stored.
        blocking(full).await?;
        *done = number;
        Ok(())
    }
}

#[cfg(test)]
#[path = "durable_tests.rs"]
mod tests;
