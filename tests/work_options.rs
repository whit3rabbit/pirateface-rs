//! `pf work` guards that run before or around a job: the lane lock comes before --clear-progress, a
//! bad download rate is refused up front, and a transient answer to the last lease renewal keeps the
//! lease and the finished hashes instead of giving the job back.
#![allow(clippy::unwrap_used)]

mod work_support;

use std::sync::{Arc, Mutex};

use pirateface::Error;
use pirateface::work::{self, Hooks, Lane, NoProgress, Sleeper, WorkOptions};
use serde_json::json;
use wiremock::MockServer;
use work_support::*;

/// Records each pause and stops the loop after `stop_after` of them.
fn sleeper(stop_after: usize) -> (Sleeper, Arc<Mutex<Vec<u64>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    let sleep: Sleeper = Arc::new(move |secs| {
        let s = s.clone();
        Box::pin(async move {
            let mut v = s.lock().unwrap();
            v.push(secs);
            if v.len() >= stop_after {
                return Err(Error::Cancelled);
            }
            Ok(())
        })
    });
    (sleep, seen)
}

fn lane(dir: &std::path::Path) -> Lane {
    Lane {
        dir: dir.join("state"),
        name: Some("t".into()),
    }
}

fn opts(dir: &std::path::Path) -> WorkOptions {
    WorkOptions {
        name: Some("t".into()),
        idle: 7,
        connections: 1,
        state_dir: Some(dir.join("state")),
        ..Default::default()
    }
}

async fn go(
    site: &str,
    hf: &str,
    dir: &std::path::Path,
    o: WorkOptions,
    sleep: Sleeper,
) -> pirateface::Result<u8> {
    let c = config(site, hf, dir, None);
    let hooks = Hooks {
        sleep: Some(sleep),
        progress: Arc::new(NoProgress),
    };
    work::run_consented(&c, KEY.into(), o, hooks).await
}

#[tokio::test(flavor = "multi_thread")]
async fn clear_progress_never_deletes_a_running_workers_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let l = lane(dir.path());
    std::fs::create_dir_all(&l.dir).unwrap();
    std::fs::write(l.files_path(), b"{\"files\": []}").unwrap();
    std::fs::write(l.blocks_path(), b"x").unwrap();
    let _running = work::state::lock(&l).ok().unwrap();
    let o = WorkOptions {
        clear_progress: true,
        ..opts(dir.path())
    };
    let (sleep, _) = sleeper(1);
    let e = go(
        "http://127.0.0.1:9",
        "http://127.0.0.1:9",
        dir.path(),
        o,
        sleep,
    )
    .await
    .unwrap_err();
    assert!(
        e.to_string()
            .contains("already has an active checkpoint lock"),
        "{e}"
    );
    assert!(l.files_path().exists() && l.blocks_path().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rate_that_is_not_positive_is_refused_before_anything_runs() {
    let dir = tempfile::tempdir().unwrap();
    for rate in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::MAX] {
        let o = WorkOptions {
            max_download_rate: Some(rate),
            ..opts(dir.path())
        };
        let (sleep, seen) = sleeper(1);
        let e = go(
            "http://127.0.0.1:9",
            "http://127.0.0.1:9",
            dir.path(),
            o,
            sleep,
        )
        .await
        .unwrap_err();
        assert!(matches!(e, Error::Invalid(_)), "{rate}: {e}");
        assert!(seen.lock().unwrap().is_empty());
    }
    assert!(
        !lane(dir.path()).lock_path().exists(),
        "refused before the lane is touched"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_busy_last_renewal_keeps_the_lease_and_resumes_without_streaming_again() {
    let data = vec![("a", vec![b'a'; 300_000]), ("b", vec![b'b'; 17])];
    let site = WorkSite::default();
    let site_server = MockServer::start().await;
    site.mount(&site_server, json!([{"path": "a", "block": 0}]))
        .await;
    let hf = HfFiles::new(&data);
    let hf_server = hf_server(&hf, false).await;
    let dir = tempfile::tempdir().unwrap();
    site.script_leases(vec![(200, job("job", &data))]);
    // Before streaming: 200. After the build: 503, which only means "ask again".
    site.renewals
        .lock()
        .unwrap()
        .extend([(200, json!({"ok": true})), (503, json!({"error": "busy"}))]);
    let (sleep, seen) = sleeper(2);
    let r = go(
        &site_server.uri(),
        &hf_server.uri(),
        dir.path(),
        opts(dir.path()),
        sleep,
    )
    .await;
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    // Paused (30 s), resumed the saved lease, submitted, then found nothing queued (7 s).
    assert_eq!(*seen.lock().unwrap(), [30, 7]);
    let kinds = site.kinds();
    assert!(!kinds.contains(&"release".to_string()), "{kinds:?}");
    assert_eq!(
        kinds.iter().filter(|k| *k == "complete").count(),
        1,
        "{kinds:?}"
    );
    // Every file was streamed once (a probe and one span each): the resumed build used saved hashes.
    assert_eq!(hf.seen().len(), 4);
    assert!(!lane(dir.path()).lease_path().exists());
}
