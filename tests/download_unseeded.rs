//! A listed repo nobody seeds comes straight from Hugging Face: no swarm is started and no stall is
//! waited out. Offline: were the swarm wrongly tried, it has no DHT and only a loopback listener.

#![cfg(feature = "torrent")]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use pirateface::bencode::{Value, encode};
use pirateface::download::{Downloader, Event, Request, Source};
use sha2::{Digest, Sha256};
use wiremock::matchers::{path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const BODY: &[u8] = b"model weights, honest bytes";

#[tokio::test]
async fn an_unseeded_repo_never_starts_the_swarm() {
    let sha = hex::encode(Sha256::digest(BODY));
    let info = Value::dict([
        ("length", Value::Int(BODY.len() as i64)),
        ("name", Value::str("w.bin")),
        ("piece length", Value::Int(16384)),
        ("pieces", Value::bytes(sha1::Sha1::digest(BODY).to_vec())),
    ]);
    let v1 = hex::encode(sha1::Sha1::digest(encode(&info)));
    let torrent = encode(&Value::dict([("info", info)]));

    let hf = MockServer::start().await;
    Mock::given(path_regex(r"^/api/models/org/model/revision/main$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "sha": COMMIT,
            "siblings": [{"rfilename": "w.bin", "size": BODY.len(), "lfs": {"sha256": sha, "size": BODY.len()}}]
        })))
        .mount(&hf)
        .await;
    Mock::given(path(format!("/org/model/resolve/{COMMIT}/w.bin")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY.to_vec()))
        .mount(&hf)
        .await;
    let site = MockServer::start().await;
    let entry = serde_json::json!({"repoId": "org/model", "revision": COMMIT, "hf": true,
        "seeders": 0, "leechers": 1, "magnet": format!("magnet:?xt=urn:btih:{v1}"),
        "torrent": format!("/api/torrents/{v1}.torrent"), "files": [{"path": "w.bin", "sha256": sha}]});
    Mock::given(path("/api/torrents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(entry))
        .mount(&site)
        .await;
    // The listing is usable: the seeder count alone decides.
    Mock::given(path(format!("/api/torrents/{v1}.torrent")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(torrent))
        .expect(1)
        .mount(&site)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let mut config = common::config(&site.uri(), &hf.uri(), dir.path());
    config.use_swarm = true;
    config.no_dht = true;
    config.listen_addr = "127.0.0.1:0".parse().unwrap();
    config.stall_timeout = Duration::from_secs(1);
    let swarm_dir = config.swarm_dir();
    let seen = Arc::new(Mutex::new((Vec::new(), Vec::new())));
    let log = seen.clone();
    let dl = Downloader::new(config)
        .unwrap()
        .with_events(Arc::new(move |e| match e {
            Event::Note(n) => log.lock().unwrap().0.push(n),
            Event::FileStart { source, .. } => log.lock().unwrap().1.push(source),
            _ => {}
        }));
    let out = dl
        .download(&Request {
            repo: "org/model".into(),
            ..Request::default()
        })
        .await
        .unwrap();
    assert_eq!(std::fs::read(&out.files[0].local).unwrap(), BODY);
    let (notes, tried) = &*seen.lock().unwrap();
    assert_eq!(tried, &[Source::HuggingFace]);
    assert!(!swarm_dir.exists(), "the swarm was started");
    assert_eq!(
        notes,
        &["org/model: nobody is seeding it right now; using Hugging Face"]
    );
}
