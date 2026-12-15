//! `fetch_hashed`: the digest covers every byte of the finished file, including a resumed prefix read
//! back from disk, so a bad prefix is caught without a second full read.

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::time::Duration;

use pirateface::hf::fetch::fetch_hashed;
use pirateface::util::hash::Fingerprint;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{header, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn body() -> Vec<u8> {
    (0..300_000u32).map(|i| (i * 7 + i / 13) as u8).collect()
}

fn sha(d: &[u8]) -> String {
    hex::encode(Sha256::digest(d))
}

async fn fetch(server: &MockServer, tmp: &std::path::Path, fp: &Fingerprint, size: u64) -> String {
    let client = reqwest::Client::new();
    let url = format!("{}/f", server.uri());
    fetch_hashed(
        || client.get(&url),
        tmp,
        Some(size),
        Duration::from_secs(10),
        &|_| {},
        &CancellationToken::new(),
        Some(fp.hasher(size)),
        true,
    )
    .await
    .unwrap()
    .unwrap()
}

#[tokio::test]
async fn fresh_download_digest_matches() {
    let server = MockServer::start().await;
    let b = body();
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b.clone()))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let tmp = dir.path().join("f.part");
    let fp = Fingerprint::Sha256(sha(&b));
    assert_eq!(fetch(&server, &tmp, &fp, b.len() as u64).await, fp.hex());
    assert_eq!(std::fs::read(&tmp).unwrap(), b);
}

async fn resume_server(b: &[u8], half: usize) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(header("range", format!("bytes={half}-").as_str()))
        .respond_with(
            ResponseTemplate::new(206)
                .insert_header(
                    "content-range",
                    format!("bytes {half}-{}/{}", b.len() - 1, b.len()).as_str(),
                )
                .set_body_bytes(b[half..].to_vec()),
        )
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn resumed_prefix_is_hashed_from_disk() {
    let b = body();
    let half = b.len() / 2;
    let server = resume_server(&b, half).await;
    let dir = tempfile::tempdir().unwrap();
    let tmp = dir.path().join("f.part");
    std::fs::write(&tmp, &b[..half]).unwrap();
    let fp = Fingerprint::Sha256(sha(&b));
    assert_eq!(fetch(&server, &tmp, &fp, b.len() as u64).await, fp.hex());

    // A corrupt prefix on disk must change the digest.
    let mut bad = b[..half].to_vec();
    bad[10] ^= 1;
    std::fs::write(&tmp, &bad).unwrap();
    assert_ne!(fetch(&server, &tmp, &fp, b.len() as u64).await, fp.hex());
}

#[tokio::test]
async fn complete_file_on_disk_is_hashed_not_trusted() {
    let server = MockServer::start().await;
    let b = body();
    let dir = tempfile::tempdir().unwrap();
    let tmp = dir.path().join("f.part");
    let mut bad = b.clone();
    bad[0] ^= 1;
    std::fs::write(&tmp, &bad).unwrap();
    let fp = Fingerprint::Sha256(sha(&b));
    assert_ne!(fetch(&server, &tmp, &fp, b.len() as u64).await, fp.hex());
}

#[tokio::test]
async fn git_blob_id_digest() {
    let server = MockServer::start().await;
    let b = body();
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b.clone()))
        .mount(&server)
        .await;
    let mut h = sha1::Sha1::new();
    sha1::Digest::update(&mut h, format!("blob {}\0", b.len()).as_bytes());
    sha1::Digest::update(&mut h, &b);
    let fp = Fingerprint::GitSha1(hex::encode(sha1::Digest::finalize(h)));
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        fetch(&server, &dir.path().join("g.part"), &fp, b.len() as u64).await,
        fp.hex()
    );
}
