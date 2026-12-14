//! A listed repo whose site .torrent cannot be used asks peers for the file list (as the Python
//! client's libtorrent session does with the magnet) before falling back to Hugging Face. Offline:
//! no DHT, no trackers, a loopback listener, so no peer ever answers.

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use pirateface::download::{Downloader, Event, Request, Source};
use sha2::{Digest, Sha256};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const V1: &str = "89abcdef0123456789abcdef0123456789abcdef";
const BODY: &[u8] = b"model weights, honest bytes";

#[tokio::test]
async fn unusable_site_torrent_asks_peers_then_hugging_face() {
    let sha = hex::encode(Sha256::digest(BODY));
    let hf = MockServer::start().await;
    Mock::given(path_regex(r"^/api/models/org/model/revision/main$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "sha": COMMIT,
            "siblings": [{"rfilename": "w.bin", "size": BODY.len(), "lfs": {"sha256": sha, "size": BODY.len()}}]
        })))
        .mount(&hf)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/org/model/resolve/{COMMIT}/w.bin")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY.to_vec()))
        .mount(&hf)
        .await;
    let site = MockServer::start().await;
    let entry = serde_json::json!({"repoId": "org/model", "revision": COMMIT, "hf": true,
        "magnet": format!("magnet:?xt=urn:btih:{V1}"), "torrent": format!("/api/torrents/{V1}.torrent"),
        "files": [{"path": "w.bin", "sha256": sha}]});
    Mock::given(path("/api/torrents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(entry))
        .mount(&site)
        .await;
    Mock::given(path(format!("/api/torrents/{V1}.torrent")))
        .respond_with(ResponseTemplate::new(200).set_body_string("not a torrent"))
        .mount(&site)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let mut config = common::config(&site.uri(), &hf.uri(), dir.path());
    config.use_swarm = true;
    config.no_dht = true;
    config.listen_addr = "127.0.0.1:0".parse().unwrap();
    config.metadata_timeout = Duration::from_secs(1);
    let notes = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = notes.clone();
    let dl = Downloader::new(config)
        .unwrap()
        .with_events(Arc::new(move |e| {
            if let Event::Note(n) = e {
                seen.lock().unwrap().push(n);
            }
        }));
    let out = dl
        .download(&Request {
            repo: "org/model".into(),
            ..Request::default()
        })
        .await
        .unwrap();
    assert_eq!(out.files[0].source, Source::HuggingFace);
    assert_eq!(std::fs::read(&out.files[0].local).unwrap(), BODY);
    let notes = notes.lock().unwrap().join("\n");
    assert!(notes.contains("asking peers for the file list"), "{notes}");
    assert!(notes.contains("no file list from peers"), "{notes}");
}
