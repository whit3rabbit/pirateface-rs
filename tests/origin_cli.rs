//! The `pf origin` and `pf dedupe` binaries: exit codes and which stream each line goes to. Offline:
//! temp folders, and a local mock server named by PF_API_BASE in the child's environment only.

// Unix only: the expected lines spell paths with "/".
#![cfg(all(unix, feature = "cli"))]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output};

use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn pf(dir: &Path, args: &[&str], api_base: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pf"))
        .args(args)
        .current_dir(dir)
        .env("PF_API_BASE", api_base)
        .env("PF_API", "http://127.0.0.1:9")
        .env("PF_LOG", "off")
        .env("HF_HUB_CACHE", dir.join("no-hub"))
        .output()
        .unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn files(dir: &Path) -> String {
    let big = vec![b'A'; 1 << 20];
    fs::create_dir_all(dir.join("m")).unwrap();
    fs::write(dir.join("m/big.bin"), &big).unwrap();
    fs::write(dir.join("m/tiny.txt"), b"t").unwrap();
    hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&big))
}

#[test]
fn origin_index_mode() {
    let dir = tempfile::tempdir().unwrap();
    let digest = files(dir.path());
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    writeln!(
        enc,
        r#"{{"sha256":"{digest}","source":"hf","repo_or_tag":"o/m"}}"#
    )
    .unwrap();
    fs::write(dir.path().join("idx.gz"), enc.finish().unwrap()).unwrap();

    let out = pf(
        dir.path(),
        &["origin", "--index", "idx.gz", "m"],
        "http://127.0.0.1:9",
    );
    assert_eq!(text(&out.stdout), "m/big.bin  HF o/m\n");
    assert_eq!(
        text(&out.stderr),
        "skipped 1 file(s) under 1 MiB (--all to include)\n"
    );
    assert_eq!(out.status.code(), Some(0));

    // --all: the tiny file has no origin, so the exit status is 1.
    let out = pf(
        dir.path(),
        &["origin", "--all", "--index", "idx.gz", "m"],
        "http://127.0.0.1:9",
    );
    assert_eq!(
        text(&out.stdout),
        "m/big.bin  HF o/m\nm/tiny.txt  No origin match\n"
    );
    assert_eq!(out.status.code(), Some(1));

    // Nothing to hash: exit 1 with nothing on stdout.
    let out = pf(
        dir.path(),
        &["origin", "--index", "idx.gz", "nope"],
        "http://127.0.0.1:9",
    );
    assert_eq!(text(&out.stdout), "");
    assert_eq!(
        text(&out.stderr),
        "error: nope is not a file or directory\n"
    );
    assert_eq!(out.status.code(), Some(1));

    let out = pf(
        dir.path(),
        &["origin", "--index", "m/tiny.txt", "m"],
        "http://127.0.0.1:9",
    );
    assert!(
        text(&out.stderr)
            .ends_with("error: could not read m/tiny.txt (Not a gzipped file (b't'))\n")
    );
    assert_eq!(out.status.code(), Some(1));
}

#[tokio::test]
async fn origin_live_mode() {
    let dir = tempfile::tempdir().unwrap();
    let digest = files(dir.path());
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/trust/by-sha256"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": { digest.clone(): [{"source": "modelscope", "repo_or_tag": "o/m"}] }
        })))
        .expect(1)
        .mount(&server)
        .await;
    let base = format!("{}/", server.uri());
    let d = dir.path().to_path_buf();
    let out = tokio::task::spawn_blocking(move || pf(&d, &["origin", "--json", "m"], &base))
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json[0]["path"], "m/big.bin");
    assert_eq!(json[0]["origin_label"], "ModelScope o/m");
    assert_eq!(json[0]["size_bytes"], 1 << 20);
    assert_eq!(out.status.code(), Some(0));

    let d = dir.path().to_path_buf();
    let out = tokio::task::spawn_blocking(move || pf(&d, &["origin", "m"], "http://127.0.0.1:9"))
        .await
        .unwrap();
    let err = text(&out.stderr);
    assert!(
        err.contains("error: could not reach the trust API ("),
        "{err}"
    );
    assert!(
        err.ends_with("). Use --index with a trust-index.jsonl.gz for offline.\n"),
        "{err}"
    );
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn dedupe_exit_codes() {
    let dir = tempfile::tempdir().unwrap();
    // Default cache: HF_HUB_CACHE (missing here).
    let out = pf(dir.path(), &["dedupe"], "http://127.0.0.1:9");
    assert_eq!(
        text(&out.stderr),
        format!(
            "error: Hugging Face cache not found at {}\n",
            dir.path().join("no-hub").display()
        )
    );
    assert_eq!(out.status.code(), Some(1));
    let out = pf(
        dir.path(),
        &["dedupe", "--cache", ".", "--apply"],
        "http://127.0.0.1:9",
    );
    if cfg!(unix) {
        assert!(text(&out.stdout).starts_with("cache: .\n"));
        assert_eq!(out.status.code(), Some(0));
    } else {
        assert_eq!(out.status.code(), Some(1));
    }
}
