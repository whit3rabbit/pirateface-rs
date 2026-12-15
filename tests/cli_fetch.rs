//! The `pf download`, `pf find-model` and `pf index` binaries: what lands on stdout vs stderr, exit
//! codes and argument checks. Offline: mock servers named in the child's environment only.

// Unix only: a cleared environment on Windows lacks what the runtime needs, and paths spell "/".
#![cfg(all(unix, feature = "cli"))]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

mod cli_support;

use cli_support::{DEAD, err, fails_with, out, pf, pf_async};
use sha2::{Digest, Sha256};
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const BODY: &[u8] = b"model weights, honest bytes";
const INFOHASH: &str = "fd55f4db710a8b485d1cbc9fdf251e3e66291c23";

fn sha(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Hugging Face serves org/model at COMMIT with one file; the site lists nothing.
async fn servers() -> (MockServer, MockServer) {
    let hf = MockServer::start().await;
    Mock::given(path("/api/models/org/model/revision/main"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "sha": COMMIT,
            "siblings": [{"rfilename": "w.bin", "size": BODY.len(),
                          "lfs": {"sha256": sha(BODY), "size": BODY.len()}}]
        })))
        .mount(&hf)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/org/model/resolve/{COMMIT}/w.bin")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY.to_vec()))
        .mount(&hf)
        .await;
    let site = MockServer::start().await;
    Mock::given(path("/api/torrents"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&site)
        .await;
    (site, hf)
}

#[tokio::test]
async fn download_prints_only_the_snapshot_path() {
    let (site, hf) = servers().await;
    let dir = tempfile::tempdir().unwrap();
    let env = [("PF_API", site.uri()), ("HF_ENDPOINT", hf.uri())];
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();

    let o = pf_async(dir.path(), &["download", "-q", "org/model"], &env).await;
    assert_eq!(o.status.code(), Some(0), "stderr {:?}", err(&o));
    let snap = dir
        .path()
        .join(format!("hub/models--org--model/snapshots/{COMMIT}"));
    // Canonical forms: the temp dir may sit behind a symlink (/var -> /private/var on macOS).
    let printed = std::fs::canonicalize(out(&o).trim_end()).unwrap();
    assert_eq!(printed, std::fs::canonicalize(&snap).unwrap());
    assert_eq!(out(&o).lines().count(), 1, "stdout is result paths only");
    assert_eq!(std::fs::read(snap.join("w.bin")).unwrap(), BODY);

    for quiet in [false, true] {
        let mut args = vec!["download", "org/model"];
        if quiet {
            args.push("-q");
        }
        let result = pf_async(dir.path(), &args, &env).await;
        assert!(result.status.success(), "{}", err(&result));
        assert_eq!(out(&result), out(&o));
        assert!(!err(&result).contains("unofficial"));
        assert!(!err(&result).contains('\x1b'));
        assert_eq!(err(&result).is_empty(), quiet);
    }

    // --file prints each file's path instead, and --local-dir puts it there.
    let o = pf_async(
        dir.path(),
        &[
            "download",
            "-q",
            "org/model",
            "--file",
            "w.bin",
            "--local-dir",
            "here",
        ],
        &env,
    )
    .await;
    assert_eq!(o.status.code(), Some(0), "stderr {:?}", err(&o));
    // Printed as given: relative to the child's folder.
    assert_eq!(out(&o), "here/w.bin\n");
    assert_eq!(std::fs::read(dir.path().join("here/w.bin")).unwrap(), BODY);
}

#[test]
fn download_argument_checks() {
    let dir = tempfile::tempdir().unwrap();
    let magnet = format!("magnet:?xt=urn:btih:{INFOHASH}");
    let cases: &[(&[&str], i32, &str)] = &[
        (
            &["download", &magnet, "--revision", "main"],
            1,
            "--revision can't be used with a magnet",
        ),
        (
            &["download", INFOHASH, "--hf-first"],
            1,
            "--hf-first can't be used with a magnet",
        ),
        (
            &["download", INFOHASH, "--file", "a"],
            1,
            "--file can't be used with a magnet",
        ),
        (&["download", "org/model", "--file", "../x"], 2, "--file"),
        (&["download", "org/model", "--max-workers", "0"], 2, "0"),
        (
            &[
                "download",
                "org/model",
                "--no-upload",
                "--max-upload-rate",
                "1",
            ],
            1,
            "no-upload can't be combined",
        ),
    ];
    for (args, code, needle) in cases {
        fails_with(&pf(dir.path(), args, &[]), *code, needle);
    }
}

#[test]
fn download_with_nothing_reachable_fails() {
    let dir = tempfile::tempdir().unwrap();
    let o = pf(dir.path(), &["download", "-q", "org/model"], &[]);
    assert_ne!(o.status.code(), Some(0));
    assert!(
        out(&o).is_empty(),
        "no result path on failure: {:?}",
        out(&o)
    );
}

#[tokio::test]
async fn find_model_lists_rows_or_says_none() {
    let dir = tempfile::tempdir().unwrap();
    let big = vec![b'B'; 1 << 20];
    std::fs::write(dir.path().join("big.bin"), &big).unwrap();
    let digest = sha(&big);
    let site = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/files/by-sha256"))
        .and(body_json(serde_json::json!({ "hashes": [digest] })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            digest.clone(): [{"repoId": "o/m", "path": "w.bin", "length": 1_048_576,
                              "infohash": INFOHASH}]
        })))
        .up_to_n_times(1)
        .mount(&site)
        .await;
    let uri = site.uri();
    let env = [("PF_API", uri.as_str())];

    let o = pf_async(dir.path(), &["find-model", "big.bin"], &env).await;
    assert_eq!(o.status.code(), Some(0), "stderr {:?}", err(&o));
    assert_eq!(out(&o), "o/m  w.bin  (1.0 MB, fd55f4db710a)\n");
    assert!(err(&o).contains(&format!("hash: {digest}")));

    // The same lookup answered with no rows: exit 1, nothing on stdout.
    Mock::given(method("POST"))
        .and(path("/api/files/by-sha256"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ digest.clone(): [] })),
        )
        .mount(&site)
        .await;
    let o = pf_async(dir.path(), &["find-model", "big.bin"], &env).await;
    fails_with(&o, 1, "no listed model holds this file");
    assert!(out(&o).is_empty());
}

#[test]
fn find_model_refuses_small_missing_and_unreachable() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("tiny"), b"t").unwrap();
    std::fs::write(dir.path().join("big"), vec![0u8; 1 << 20]).unwrap();
    fails_with(
        &pf(dir.path(), &["find-model", "tiny"], &[]),
        1,
        "too small to identify",
    );
    fails_with(
        &pf(dir.path(), &["find-model", "nope"], &[]),
        1,
        "is not a file",
    );
    fails_with(&pf(dir.path(), &["find-model", "big"], &[]), 1, DEAD);
}

#[test]
fn index_reports_the_cached_copy() {
    let dir = tempfile::tempdir().unwrap();
    let o = pf(dir.path(), &["index"], &[]);
    fails_with(&o, 1, "no cached index yet");

    let shards = dir.path().join("cache/index/shards");
    std::fs::create_dir_all(&shards).unwrap();
    let ws = "https%3A%2F%2Fpirateface.co%2Fapi%2Fws%2Facme%2Fmodel";
    std::fs::write(
        shards.join("2026-01-02.txt"),
        format!("magnet:?xt=urn:btih:{INFOHASH}&ws={ws}\n"),
    )
    .unwrap();
    let o = pf(dir.path(), &["index"], &[]);
    assert_eq!(o.status.code(), Some(0), "stdout {:?}", out(&o));
    let text = out(&o);
    assert!(
        text.starts_with("build     2026-01-02\nmodels    1\n"),
        "{text:?}"
    );

    fails_with(
        &pf(dir.path(), &["index", "--sync", "--add"], &[]),
        2,
        "--add",
    );
}
