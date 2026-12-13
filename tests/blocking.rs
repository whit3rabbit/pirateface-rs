//! The synchronous facade end to end, against mock servers (no swarm, no network).

#![cfg(feature = "blocking")]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

mod common;

use sha2::{Digest, Sha256};
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

const COMMIT: &str = "89abcdef0123456789abcdef0123456789abcdef";

#[test]
fn get_without_an_async_runtime() {
    let body = b"{\"hidden_size\": 8}".to_vec();
    let sha = hex::encode(Sha256::digest(&body));
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (hf, site) = rt.block_on(async {
        let hf = MockServer::start().await;
        let info = serde_json::json!({"sha": COMMIT, "siblings": [{"rfilename": "config.json", "size": body.len(), "lfs": {"sha256": sha, "size": body.len()}}]});
        Mock::given(path("/api/models/org/tiny/revision/main")).respond_with(ResponseTemplate::new(200).set_body_json(info)).mount(&hf).await;
        Mock::given(path(format!("/org/tiny/resolve/{COMMIT}/config.json"))).respond_with(ResponseTemplate::new(200).set_body_bytes(body.clone())).mount(&hf).await;
        let site = MockServer::start().await;
        Mock::given(path("/api/torrents")).respond_with(ResponseTemplate::new(404)).mount(&site).await;
        (hf, site)
    });
    let dir = tempfile::tempdir().unwrap();
    let pf = pirateface::blocking::Client::new(common::config(&site.uri(), &hf.uri(), dir.path()))
        .unwrap();
    let got = pf.get("org/tiny", None, "config.json").unwrap();
    assert_eq!(std::fs::read(got).unwrap(), body);
    drop(pf);
    drop(rt);
}
