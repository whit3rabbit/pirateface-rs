//! `fetch_ranged` against a mock server that honours (or ignores, or misreports) Range requests: the
//! file is whole and exact, its digest covers the bytes on disk, and a bad answer leaves no partial file.

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use pirateface::hf::ranged::{SPAN, fetch_ranged};
use pirateface::util::hash::Fingerprint;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate, matchers::method};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Honest,
    IgnoresRange,
    WrongRange,
    FlipsAByte,
}

struct Ranges {
    body: Arc<Vec<u8>>,
    mode: Mode,
    hits: Arc<AtomicUsize>,
}

impl Respond for Ranges {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        self.hits.fetch_add(1, Ordering::Relaxed);
        let range = req
            .headers
            .get("range")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("bytes="))
            .and_then(|v| v.split_once('-'))
            .map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()));
        let len = self.body.len();
        match (self.mode, range) {
            (Mode::IgnoresRange, _) | (_, None) => {
                ResponseTemplate::new(200).set_body_bytes(self.body.to_vec())
            }
            (mode, Some((a, b))) => {
                let mut part = self.body[a..=b].to_vec();
                if mode == Mode::FlipsAByte && a > 0 {
                    part[7] ^= 1;
                }
                let shown = if mode == Mode::WrongRange { a + 1 } else { a };
                ResponseTemplate::new(206)
                    .insert_header("content-range", format!("bytes {shown}-{b}/{len}").as_str())
                    .set_body_bytes(part)
            }
        }
    }
}

fn body() -> Vec<u8> {
    let len = 2 * SPAN as usize + 5_000;
    (0..len)
        .map(|i| (i.wrapping_mul(31) ^ (i >> 11)) as u8)
        .collect()
}

async fn run(
    mode: Mode,
) -> (
    pirateface::Result<Option<String>>,
    Vec<u8>,
    String,
    std::path::PathBuf,
    tempfile::TempDir,
    usize,
) {
    let b = Arc::new(body());
    let hits = Arc::new(AtomicUsize::new(0));
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(Ranges {
            body: b.clone(),
            mode,
            hits: hits.clone(),
        })
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let tmp = dir.path().join("f.part");
    let fp = Fingerprint::Sha256(hex::encode(Sha256::digest(b.as_slice())));
    let client = reqwest::Client::new();
    let url = format!("{}/f", server.uri());
    let r = fetch_ranged(
        || client.get(&url),
        &tmp,
        b.len() as u64,
        4,
        Duration::from_secs(20),
        &|_| {},
        &CancellationToken::new(),
        Some(fp.hasher(b.len() as u64)),
        true,
    )
    .await;
    (
        r,
        b.to_vec(),
        fp.hex().to_owned(),
        tmp,
        dir,
        hits.load(Ordering::Relaxed),
    )
}

#[tokio::test]
async fn spans_reassemble_the_file_and_its_digest() {
    let (r, b, want, tmp, _dir, hits) = run(Mode::Honest).await;
    assert_eq!(r.unwrap().as_deref(), Some(want.as_str()));
    assert_eq!(std::fs::read(&tmp).unwrap(), b);
    assert_eq!(hits, 3, "one request per span");
}

#[tokio::test]
async fn a_server_without_ranges_gets_one_stream() {
    let (r, b, _want, tmp, _dir, _hits) = run(Mode::IgnoresRange).await;
    // The caller hashes it from disk in this case.
    assert_eq!(r.unwrap(), None);
    assert_eq!(std::fs::read(&tmp).unwrap(), b);
}

#[tokio::test]
async fn a_wrong_range_fails_and_leaves_nothing() {
    let (r, _b, _want, tmp, _dir, _hits) = run(Mode::WrongRange).await;
    assert!(r.is_err());
    assert!(
        !tmp.exists(),
        "a file with holes must not stay for a resume"
    );
}

#[tokio::test]
async fn corrupt_span_changes_the_digest() {
    let (r, _b, want, _tmp, _dir, _hits) = run(Mode::FlipsAByte).await;
    assert_ne!(r.unwrap().as_deref(), Some(want.as_str()));
}
