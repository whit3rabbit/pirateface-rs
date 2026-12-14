//! `pf keep` end to end through the binary, offline: the site is a mock and PF_NO_DHT keeps the DHT
//! out of it, so only the wiring, messages and exit codes are under test.

#![cfg(feature = "cli")]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::process::{Command, Output};

use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn pf(api: &str, args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_pf"))
        .args(args)
        .env("PF_API", api)
        .env("PF_NO_DHT", "1")
        .env("PF_LOG", "off") // the http:// PF_API warning
        .env("PF_CACHE", dir.path().join("cache"))
        .env("XDG_CONFIG_HOME", dir.path().join("cfg"))
        .env_remove("PIRATEFACE_KEY")
        .output()
        .unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn resolve_without_a_pointer() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/provenance"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"repo":"org/model","entries":[{"repoId":"Org/Model","revision":"0123456789","witnessedAt":"2026-01-02T03:04:05Z"}],"files":[{"size":2000}]}"#,
        ))
        .mount(&server)
        .await;
    let uri = server.uri();
    let out = tokio::task::spawn_blocking(move || {
        pf(
            &uri,
            &["keep", "resolve", "https://huggingface.co/Org/Model"],
        )
    })
    .await
    .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stdout),
        "Published by Org on Hugging Face\nWitnessed by Pirate Face on 2026-01-02 (revision 0123456, 1 file, 2.0 kB)\n"
    );
    assert_eq!(text(&out.stderr), "no pointer for org/model on the DHT\n");
}

#[test]
fn bad_input_is_exit_1() {
    let out = pf("http://127.0.0.1:9", &["keep", "resolve", "nope"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        "error: nope is not a repo id (author/model)\n"
    );

    let note = "n".repeat(81);
    let out = pf(
        "http://127.0.0.1:9",
        &["keep", "publish", "x", "--repo", "a/b", "--note", &note],
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        "error: --note is 81 characters; 80 at most\n"
    );

    let out = pf(
        "http://127.0.0.1:9",
        &["keep", "publish", "x.torrent", "--repo", "a/b"],
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        "error: x.torrent is neither a .torrent file, a magnet:? URI or a bare infohash (40-hex v1, 64-hex v2)\n"
    );
}

#[test]
fn publish_once_with_no_dht() {
    let torrent = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/qwen3-0.6b.torrent"
    );
    let out = pf(
        "http://127.0.0.1:9",
        &[
            "keep",
            "publish",
            torrent,
            "--repo",
            "Qwen/Qwen3-0.6B",
            "--once",
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stdout),
        "b534b9b76ce4611f616f4cea9f57997cec88dedd  not stored: no DHT node answered\n"
    );
    assert_eq!(text(&out.stderr), "");
}
