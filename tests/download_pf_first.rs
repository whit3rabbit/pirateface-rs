//! Repos in the pirateface/ namespace, which are asked of Pirate Face before Hugging Face, and
//! PF_DISABLE, which skips that ask (mock servers only, no network).

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

mod common;

use pirateface::bencode::{Value, encode};
use pirateface::download::{Downloader, Request};
use sha2::{Digest, Sha256};
use wiremock::matchers::{path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const BODY: &[u8] = b"model weights, honest bytes";

fn sha(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn torrent() -> (Vec<u8>, String) {
    let info = Value::dict([
        (
            "files",
            Value::List(vec![Value::dict([
                ("length", Value::Int(BODY.len() as i64)),
                ("path", Value::List(vec![Value::str("w.bin")])),
            ])]),
        ),
        ("name", Value::str("m")),
        ("piece length", Value::Int(16384)),
        ("pieces", Value::bytes(sha1::Sha1::digest(BODY).to_vec())),
    ]);
    let v1 = hex::encode(sha1::Sha1::digest(encode(&info)));
    (encode(&Value::dict([("info", info)])), v1)
}

/// pirateface/ repos are asked of Pirate Face first, as the Python transport does: when it has the
/// repo, Hugging Face is never asked about it.
#[tokio::test]
async fn pirateface_namespace_never_asks_hugging_face() {
    let hf = MockServer::start().await;
    Mock::given(path_regex("^/"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&hf)
        .await;
    let site = MockServer::start().await;
    let (bytes, v1) = torrent();
    let entry = serde_json::json!({"repoId": "pirateface/model", "revision": COMMIT, "hf": false,
        "magnet": format!("magnet:?xt=urn:btih:{v1}"), "torrent": format!("/api/torrents/{v1}.torrent"),
        "files": [{"path": "w.bin", "sha256": sha(BODY)}]});
    Mock::given(path("/api/torrents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(entry))
        .mount(&site)
        .await;
    Mock::given(path(format!("/api/torrents/{v1}.torrent")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
        .mount(&site)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let dl = Downloader::new(common::config(&site.uri(), &hf.uri(), dir.path())).unwrap();
    let plan = dl
        .plan(&Request {
            repo: "PirateFace/model".into(),
            ..Request::default()
        })
        .await
        .unwrap();
    assert_eq!(
        plan.source,
        pirateface::download::PlanSource::PirateFaceOnly
    );
    assert_eq!(plan.files.len(), 1);
}

/// PF_DISABLE skips Pirate Face entirely: a pirateface/ repo goes straight to Hugging Face.
#[tokio::test]
async fn pf_disable_never_asks_the_site_first() {
    let site = MockServer::start().await;
    Mock::given(path_regex("^/"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&site)
        .await;
    let hf = MockServer::start().await;
    Mock::given(path_regex(r"^/api/models/pirateface/model/revision/main$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "sha": COMMIT, "siblings": [{"rfilename": "w.bin", "size": BODY.len()}]
        })))
        .mount(&hf)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let mut config = common::config(&site.uri(), &hf.uri(), dir.path());
    config.disabled = true;
    let plan = Downloader::new(config)
        .unwrap()
        .plan(&Request {
            repo: "pirateface/model".into(),
            ..Request::default()
        })
        .await
        .unwrap();
    assert_eq!(plan.source, pirateface::download::PlanSource::HuggingFace);
    site.verify().await;
}
