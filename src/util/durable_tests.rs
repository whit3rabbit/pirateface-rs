use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::*;

/// One logical clock for "when a caller asked" and "when a flush began".
#[derive(Default)]
struct Log {
    clock: AtomicU64,
    /// (began at, succeeded) per flush that ran.
    flushes: Mutex<Vec<(u64, bool)>>,
}

impl Log {
    fn tick(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::SeqCst)
    }

    /// A full flush taking `ms`, failing when `fail` says so for its index.
    fn full(
        self: &Arc<Self>,
        ms: u64,
        fail: fn(usize) -> bool,
    ) -> impl FnOnce() -> io::Result<()> + Send + 'static {
        let log = self.clone();
        move || {
            let began = log.tick();
            std::thread::sleep(Duration::from_millis(ms));
            let mut flushes = log.flushes.lock().unwrap();
            let ok = !fail(flushes.len());
            flushes.push((began, ok));
            if ok {
                Ok(())
            } else {
                Err(io::Error::other("drive said no"))
            }
        }
    }

    fn covered(&self, asked: u64) -> bool {
        let flushes = self.flushes.lock().unwrap();
        flushes.iter().any(|(began, ok)| *ok && *began > asked)
    }
}

#[tokio::test]
async fn callers_that_arrive_together_share_one_flush() {
    let (group, log) = (Group::default(), Arc::new(Log::default()));
    // Polled in order on one thread: all 50 hold their ticket before the first flush begins.
    let all = (0..50).map(|_| group.flush(log.full(5, |_| false)));
    for r in futures_util::future::join_all(all).await {
        r.unwrap();
    }
    assert_eq!(log.flushes.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flush_already_running_covers_nobody_new() {
    let (group, log) = (Arc::new(Group::default()), Arc::new(Log::default()));
    let (began_tx, began_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let first = {
        let (group, log) = (group.clone(), log.clone());
        tokio::spawn(async move {
            let slow = log.full(0, |_| false);
            let held = move || {
                // Runs after the flush was counted as begun; holds it open until released.
                let _ = began_tx.send(());
                let _ = release_rx.recv();
                slow()
            };
            group.flush(held).await
        })
    };
    tokio::task::spawn_blocking(move || began_rx.recv())
        .await
        .unwrap()
        .unwrap();
    // The first flush is running. Bytes handed over now may have missed it.
    let asked = log.tick();
    let second = {
        let (group, log) = (group.clone(), log.clone());
        tokio::spawn(async move { group.flush(log.full(0, |_| false)).await })
    };
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        !second.is_finished(),
        "returned on the strength of the running flush"
    );
    release_tx.send(()).unwrap();
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    assert_eq!(log.flushes.lock().unwrap().len(), 2);
    assert!(log.covered(asked));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nobody_returns_before_a_flush_that_began_after_they_asked() {
    let (group, log) = (Arc::new(Group::default()), Arc::new(Log::default()));
    let mut tasks = Vec::new();
    for i in 0..200u64 {
        let (group, log) = (group.clone(), log.clone());
        tasks.push(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_micros(i * 150)).await;
            let asked = log.tick();
            group.flush(log.full(2, |_| false)).await.unwrap();
            assert!(log.covered(asked), "caller {i} returned without a flush");
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    let ran = log.flushes.lock().unwrap().len();
    assert!(ran < 200, "flushes were shared ({ran} ran for 200 callers)");
}

#[tokio::test]
async fn a_failed_flush_covers_nobody() {
    let (group, log) = (Group::default(), Arc::new(Log::default()));
    let asked = log.tick();
    let all = (0..10).map(|_| group.flush(log.full(5, |n| n == 0)));
    let results = futures_util::future::join_all(all).await;
    // The caller whose flush failed hears about it; the rest wait for one that worked.
    assert!(results[0].is_err());
    assert!(results[1..].iter().all(|r| r.is_ok()));
    assert!(log.covered(asked));
    assert_eq!(log.flushes.lock().unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_flushes_real_files_and_reports_a_missing_one() {
    let dir = tempfile::tempdir().unwrap();
    let durable = Arc::new(Durable::default());
    let mut tasks = Vec::new();
    for i in 0..16 {
        let path = dir.path().join(format!("f{i}"));
        std::fs::write(&path, vec![i as u8; 4096]).unwrap();
        let durable = durable.clone();
        tasks.push(tokio::spawn(async move { durable.sync(&path).await }));
    }
    for t in tasks {
        t.await.unwrap().unwrap();
    }
    let missing = dir.path().join("missing");
    let err = durable.sync(&missing).await.unwrap_err();
    assert!(matches!(err, crate::Error::Io { .. }), "{err}");
}
