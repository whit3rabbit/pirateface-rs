//! The work loop against a scripted mock site, with a sleep that records instead of waiting (a port of
//! upstream tests/runner.py), plus whole jobs: lease, stream, prove, submit; and the refusal paths.
#![allow(clippy::unwrap_used)]

mod work_support;

use std::sync::{Arc, Mutex};

use pirateface::Error;
use pirateface::work::{self, Hooks, LEASE_HELD_PAUSE, Lane, NoProgress, Sleeper, WorkOptions};
use serde_json::{Value, json};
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

struct Run {
    site: WorkSite,
    site_server: MockServer,
    hf: HfFiles,
    _hf_server: MockServer,
    dir: tempfile::TempDir,
}

async fn servers(files: &[(&str, Vec<u8>)]) -> Run {
    let site = WorkSite::default();
    let site_server = MockServer::start().await;
    site.mount(
        &site_server,
        json!([{"path": "a", "block": 1}, {"path": "b", "block": 0}]),
    )
    .await;
    let hf = HfFiles::new(files);
    let hf_server = hf_server(&hf, false).await;
    Run {
        site,
        site_server,
        hf,
        _hf_server: hf_server,
        dir: tempfile::tempdir().unwrap(),
    }
}

impl Run {
    fn opts(&self) -> WorkOptions {
        WorkOptions {
            name: Some("t".into()),
            idle: 7,
            connections: 1,
            state_dir: Some(self.dir.path().join("state")),
            ..Default::default()
        }
    }

    fn lane(&self) -> Lane {
        Lane {
            dir: self.dir.path().join("state"),
            name: Some("t".into()),
        }
    }

    async fn go(&self, opts: WorkOptions, sleep: Sleeper) -> pirateface::Result<u8> {
        let c = config(
            &self.site_server.uri(),
            &self._hf_server.uri(),
            self.dir.path(),
            None,
        );
        let hooks = Hooks {
            sleep: Some(sleep),
            progress: Arc::new(NoProgress),
        };
        work::run_consented(&c, KEY.into(), opts, hooks).await
    }
}

fn files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("a", vec![b'a'; 600_001]),
        ("b", vec![b'b'; 32_768]),
        ("c", vec![b'c'; 17]),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_lease_waits_it_out_then_asks_again() {
    let r = servers(&[]).await;
    r.site.script_leases(vec![
        (409, json!({"leaseId": HELD, "error": "lease already held"})),
        (204, Value::Null),
    ]);
    let (sleep, seen) = sleeper(2);
    assert!(matches!(r.go(r.opts(), sleep).await, Err(Error::Cancelled)));
    assert_eq!(*seen.lock().unwrap(), [LEASE_HELD_PAUSE, 7]);
    assert_eq!(LEASE_HELD_PAUSE, 660);
    assert_eq!(r.site.kinds(), ["lease", "lease"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_saved_lease_is_dropped_and_the_lane_takes_a_new_job() {
    let r = servers(&[]).await;
    let lane = r.lane();
    let job = json!({"leaseId": "other", "repoId": "a/b", "revision": "0123456789abcdef0123456789abcdef01234567", "files": [{"path": "x.gguf", "size": 1}]});
    std::fs::create_dir_all(&lane.dir).unwrap();
    work::state::save(&lane, &parse(&job)).unwrap();
    std::fs::write(lane.files_path(), b"{}").unwrap();
    r.site
        .renewals
        .lock()
        .unwrap()
        .push_back((410, json!({"error": "expired"})));
    let (sleep, seen) = sleeper(1);
    assert!(matches!(r.go(r.opts(), sleep).await, Err(Error::Cancelled)));
    assert_eq!(*seen.lock().unwrap(), [7]);
    assert!(
        !lane.lease_path().exists(),
        "the expired lease checkpoint was kept"
    );
    assert!(
        lane.files_path().exists(),
        "the lane's hashed files were thrown away with the lease"
    );
    assert_eq!(r.site.kinds(), ["renew", "lease"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_poll_doubles_the_pause_and_a_site_answer_resets_it() {
    let r = servers(&[]).await;
    let busy = (503, json!({"error": "busy"}));
    let empty = (204, Value::Null);
    r.site.script_leases(vec![
        busy.clone(),
        busy.clone(),
        busy.clone(),
        empty.clone(),
        busy,
        empty,
    ]);
    let (sleep, seen) = sleeper(6);
    assert!(r.go(r.opts(), sleep).await.is_err());
    assert_eq!(*seen.lock().unwrap(), [30, 60, 120, 7, 30, 7]);
    assert_eq!(r.site.kinds().len(), 6);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_site_that_cannot_be_reached_is_the_same_curve() {
    let dir = tempfile::tempdir().unwrap();
    let c = config("http://127.0.0.1:9", "http://127.0.0.1:9", dir.path(), None);
    let (sleep, seen) = sleeper(6);
    let opts = WorkOptions {
        state_dir: Some(dir.path().join("state")),
        ..Default::default()
    };
    let hooks = Hooks {
        sleep: Some(sleep),
        progress: Arc::new(NoProgress),
    };
    assert!(
        work::run_consented(&c, KEY.into(), opts, hooks)
            .await
            .is_err()
    );
    assert_eq!(*seen.lock().unwrap(), [30, 60, 120, 240, 300, 300]);
}

#[tokio::test(flavor = "multi_thread")]
async fn once_exits_clean_when_nothing_is_queued_and_on_a_held_lease_reports() {
    let r = servers(&[]).await;
    let (sleep, seen) = sleeper(1);
    let once = WorkOptions {
        once: true,
        ..r.opts()
    };
    assert_eq!(r.go(once.clone(), sleep.clone()).await.unwrap(), 0);
    r.site.script_leases(vec![(
        409,
        json!({"leaseId": HELD, "error": "lease already held"}),
    )]);
    let e = r.go(once, sleep).await.unwrap_err();
    assert_eq!(
        e.to_string(),
        "lease refused (409): lease already held; no checkpoint here names it"
    );
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_lease_stops_with_the_lapse_note() {
    let r = servers(&[]).await;
    r.site
        .script_leases(vec![(403, json!({"error": "key rejected"}))]);
    let (sleep, _) = sleeper(1);
    let e = r.go(r.opts(), sleep).await.unwrap_err();
    assert_eq!(
        e.to_string(),
        "lease refused (403): key rejected. The lease lapses after 10 minutes without renewal; the request then returns to the queue."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn one_lease_one_build_and_one_submission() {
    let data = files();
    let r = servers(&data).await;
    r.site.script_leases(vec![(200, job("job", &data))]);
    let (sleep, _) = sleeper(1);
    let opts = WorkOptions {
        once: true,
        hashing_threads: 3,
        max_download_rate: Some(100.0),
        ..r.opts()
    };
    assert_eq!(r.go(opts, sleep).await.unwrap(), 0);
    let calls = r.site.calls.lock().unwrap().clone();
    let kinds: Vec<&str> = calls.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(kinds.iter().filter(|k| **k == "lease").count(), 1);
    assert!(!kinds.contains(&"release"), "{kinds:?}");
    let complete = &calls.iter().find(|(k, _)| k == "complete").unwrap().1;
    assert_eq!(complete["leaseId"], "job");
    assert_eq!(complete["blockProofParts"], 1);
    assert_eq!(
        complete["manifest"][0],
        json!({"path": "a", "sha256": sha(&data[0].1)})
    );
    let renew = &calls.iter().find(|(k, _)| k == "renew").unwrap().1;
    assert_eq!(renew["name"], "t");
    assert_eq!(renew["bytesTotal"], 600_001 + 32_768 + 17);
    // A listed job leaves nothing behind.
    let lane = r.lane();
    assert!(
        !lane.lease_path().exists() && !lane.files_path().exists() && !lane.blocks_path().exists()
    );
    assert_eq!(r.hf.seen().len(), 6);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_submission_releases_and_clears() {
    let data = files();
    let r = servers(&data).await;
    r.site.script_leases(vec![(200, job("job", &data))]);
    r.site
        .completes
        .lock()
        .unwrap()
        .push_back((422, json!({"error": "manifest mismatch"})));
    let (sleep, _) = sleeper(1);
    let once = WorkOptions {
        once: true,
        ..r.opts()
    };
    assert_eq!(r.go(once, sleep).await.unwrap(), 1);
    assert_eq!(r.site.kinds().last().map(String::as_str), Some("release"));
    assert!(!r.lane().lease_path().exists() && !r.lane().files_path().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_job_keeps_its_lease_through_the_pause_after_a_failed_submission() {
    let data = files();
    let r = servers(&data).await;
    r.site.script_leases(vec![(200, job("job", &data))]);
    // Upstream #410: the site is cooling down, with no error text.
    r.site.completes.lock().unwrap().push_back((503, json!({})));
    let (sleep, paused) = sleeper(1);
    assert!(r.go(r.opts(), sleep).await.is_err()); // the recording sleeper stops the loop
    assert_eq!(*paused.lock().unwrap(), vec![30]);
    let kinds = r.site.kinds();
    let after: Vec<&str> = kinds
        .iter()
        .skip_while(|k| *k != "complete")
        .map(String::as_str)
        .collect();
    // Renewed before the pause, and nothing given back: the hashed job is resumed, not redone.
    assert_eq!(after, ["complete", "renew"]);
    assert!(r.lane().lease_path().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_oversized_lease_is_refused_before_any_download() {
    let data = files();
    let r = servers(&data).await;
    let mut j = job("job", &data);
    j["files"][0]["size"] = json!(3u64 << 30);
    r.site.script_leases(vec![(200, j)]);
    let (sleep, _) = sleeper(1);
    let once = WorkOptions {
        once: true,
        max_size_gib: Some(1),
        ..r.opts()
    };
    let e = r.go(once, sleep).await.unwrap_err();
    assert!(
        e.to_string()
            .starts_with("org/model is 3.22 GB, over the 1 GiB cap this run asked for"),
        "{e}"
    );
    assert!(r.hf.seen().is_empty());
    assert!(
        !r.site.kinds().contains(&"release".to_owned()),
        "an oversized lease is kept to lapse"
    );
    let lease = &r.site.calls.lock().unwrap()[0].1;
    assert_eq!(lease["maxBytes"], 1u64 << 30);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gated_repo_is_refused_and_the_lease_given_back() {
    let data = files();
    let site = WorkSite::default();
    let site_server = MockServer::start().await;
    site.mount(&site_server, json!([])).await;
    let hf = HfFiles::new(&data);
    let hf_srv = hf_server(&hf, true).await;
    site.script_leases(vec![(200, job("job", &data))]);
    let dir = tempfile::tempdir().unwrap();
    let c = config(&site_server.uri(), &hf_srv.uri(), dir.path(), None);
    let (sleep, _) = sleeper(1);
    let opts = WorkOptions {
        once: true,
        state_dir: Some(dir.path().join("state")),
        ..Default::default()
    };
    let hooks = Hooks {
        sleep: Some(sleep),
        progress: Arc::new(NoProgress),
    };
    let e = work::run_consented(&c, KEY.into(), opts, hooks)
        .await
        .unwrap_err();
    assert_eq!(
        e.to_string(),
        "org/model is gated or private; refusing to stream it"
    );
    assert!(hf.seen().is_empty());
    assert_eq!(site.kinds(), ["lease", "release"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_worker_on_one_lane_is_refused() {
    let r = servers(&[]).await;
    std::fs::create_dir_all(r.lane().dir).unwrap();
    let _held = work::state::lock(&r.lane()).ok().unwrap();
    let (sleep, _) = sleeper(1);
    let e = r.go(r.opts(), sleep).await.unwrap_err();
    assert_eq!(
        e.to_string(),
        "worker t already has an active checkpoint lock; stop it or choose another --name"
    );
    assert!(r.site.kinds().is_empty());
}
