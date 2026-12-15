//! `pf work` leaves out the paths `pf submit` leaves out (upstream #413): a leased dotfile is not
//! fetched, hashed or listed, and a lease with nothing left to build is given back. The torrent's root
//! follows Packing Standard v1.1 (upstream #417).
#![allow(clippy::unwrap_used)]

mod work_support;

use std::sync::Arc;

use pirateface::Error;
use pirateface::work::{self, Hooks, NoProgress, Sleeper, WorkOptions};
use serde_json::json;
use wiremock::MockServer;
use work_support::*;

/// Stops the loop at its first pause: these jobs run with `once`, so none is expected.
fn stop() -> Sleeper {
    Arc::new(|_| Box::pin(async { Err(Error::Cancelled) }))
}

async fn run(files: &[(&str, Vec<u8>)]) -> (WorkSite, HfFiles, pirateface::Result<u8>) {
    let site = WorkSite::default();
    let site_server = MockServer::start().await;
    site.mount(&site_server, json!([{"path": "a", "block": 0}]))
        .await;
    let hf = HfFiles::new(files);
    let hf_server = hf_server(&hf, false).await;
    site.script_leases(vec![(200, job("job", files))]);
    let dir = tempfile::tempdir().unwrap();
    let c = config(&site_server.uri(), &hf_server.uri(), dir.path(), None);
    let opts = WorkOptions {
        name: Some("t".into()),
        once: true,
        connections: 1,
        state_dir: Some(dir.path().join("state")),
        ..Default::default()
    };
    let hooks = Hooks {
        sleep: Some(stop()),
        progress: Arc::new(NoProgress),
    };
    let code = work::run_consented(&c, KEY.into(), opts, hooks).await;
    (site, hf, code)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_leased_dotfile_is_not_fetched_or_listed() {
    let data = vec![
        (".gitattributes", b"*.bin lfs\n".to_vec()),
        ("a", vec![b'a'; 40_000]),
        ("sub/.cache/x", vec![b'x'; 3]),
    ];
    let (site, hf, code) = run(&data).await;
    assert_eq!(code.unwrap(), 0);
    let calls = site.calls.lock().unwrap().clone();
    let complete = &calls.iter().find(|(k, _)| k == "complete").unwrap().1;
    assert_eq!(
        complete["manifest"],
        json!([{"path": "a", "sha256": sha(&data[1].1)}])
    );
    let renew = &calls.iter().find(|(k, _)| k == "renew").unwrap().1;
    assert_eq!(renew["bytesTotal"], 40_000);
    // Packing Standard v1.1 (upstream #417): the root is <org>--<repo>@<commit_12>.
    let torrent = data_encoding::BASE64
        .decode(complete["torrent"].as_str().unwrap().as_bytes())
        .unwrap();
    let meta = pirateface::torrent::TorrentMeta::parse(&torrent).unwrap();
    assert_eq!(meta.name, format!("org--model@{}", &REV[..12]));
    assert_eq!(meta.files.len(), 1);
    assert!(
        hf.seen().iter().all(|s| !format!("{s:?}").contains(".git")),
        "{:?}",
        hf.seen()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lease_of_only_skipped_files_is_given_back() {
    let data = vec![(".gitattributes", b"*.bin lfs\n".to_vec())];
    let (site, hf, code) = run(&data).await;
    assert_eq!(
        code.unwrap_err().to_string(),
        "org/model: every leased file is excluded from the torrent; nothing to build"
    );
    assert!(hf.seen().is_empty());
    assert_eq!(site.kinds(), ["lease", "release"]);
}
