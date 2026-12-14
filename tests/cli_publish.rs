//! The `pf submit`, `pf restore`, `pf seed`, `pf smart-seed` and `pf work` binaries: argument checks,
//! prompt refusal without a terminal, and the restore and dry-run paths end to end. Offline: mock
//! servers named in the child's environment only; nothing reaches the real site.

// Unix only: a cleared environment on Windows lacks what the runtime needs.
#![cfg(all(unix, feature = "cli"))]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

mod cli_support;

use cli_support::{err, fails_with, out, pf, pf_async};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const INFOHASH: &str = "fd55f4db710a8b485d1cbc9fdf251e3e66291c23";
const KEY: &str = "pfct_test";

#[test]
fn submit_argument_checks() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("m")).unwrap();
    let cases: &[(&[&str], i32, &str)] = &[
        (&["submit"], 1, "usage: pf submit"),
        (
            &["submit", "--repo", "bad", "m"],
            1,
            "--repo must look like",
        ),
        (
            &["submit", "--repo", "o/m", "--revision", "abc", "m"],
            1,
            "40-character commit",
        ),
        (
            &["submit", "--repo", "o/m", "--name", "a b", "m"],
            1,
            "--name may only use",
        ),
        (
            &[
                "submit",
                "--repo",
                "o/m",
                "--web-seed",
                "https://x.test",
                "m",
            ],
            1,
            "only for direct listings",
        ),
        (
            &["submit", "--repo", "o/m", "nope"],
            1,
            "nope is not a folder",
        ),
        // Not a dry run, no key, no terminal: refuses instead of hanging on a hidden prompt.
        (
            &["submit", "--repo", "o/m", "m"],
            1,
            "no terminal for prompts",
        ),
    ];
    for (args, code, needle) in cases {
        fails_with(&pf(dir.path(), args, &[]), *code, needle);
    }
}

#[tokio::test]
async fn submit_direct_dry_run_sends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let m = dir.path().join("m");
    std::fs::create_dir(&m).unwrap();
    std::fs::write(m.join("w.bin"), vec![7u8; 70_000]).unwrap();
    std::fs::write(m.join("LICENSE"), b"Apache").unwrap();
    let site = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/licenses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "licenses": [{"id": "apache-2.0", "hfNames": ["apache-2.0"], "requiredFile": null}],
            "repoLicenses": []
        })))
        .mount(&site)
        .await;
    // Any POST would be a submission: the dry run must send none.
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&site)
        .await;
    let uri = site.uri();
    let o = pf_async(
        dir.path(),
        &[
            "submit",
            "--repo",
            "o/m",
            "--direct",
            "--license",
            "apache-2.0",
            "--dry-run",
            "m",
        ],
        &[("PF_API", uri.as_str())],
    )
    .await;
    assert_eq!(
        o.status.code(),
        Some(0),
        "stdout {:?} stderr {:?}",
        out(&o),
        err(&o)
    );
    assert!(dir.path().join("pirateface-m").is_dir(), "{:?}", out(&o));
}

#[tokio::test]
async fn restore_uploads_with_a_key_and_counts_failures() {
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path().join("t");
    std::fs::create_dir(&t).unwrap();
    std::fs::write(
        t.join("a.torrent"),
        b"d4:infod6:lengthi1e4:name1:a12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaaee",
    )
    .unwrap();

    // No terminal and no -y: nothing is sent.
    fails_with(
        &pf(dir.path(), &["restore", "t"], &[]),
        1,
        "no terminal for prompts",
    );
    // -y but no key: refuses, naming the variable.
    fails_with(
        &pf(dir.path(), &["restore", "-y", "t"], &[]),
        1,
        "PIRATEFACE_KEY",
    );
    fails_with(
        &pf(dir.path(), &["restore", "nothing.torrent"], &[]),
        1,
        "no .torrent files found",
    );

    let site = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/torrents/restore"))
        .and(header("authorization", format!("Bearer {KEY}").as_str()))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"repoId": "o/m", "infohash": INFOHASH})),
        )
        .up_to_n_times(1)
        .mount(&site)
        .await;
    let uri = site.uri();
    let env = [("PF_API", uri.as_str()), ("PIRATEFACE_KEY", KEY)];
    let o = pf_async(dir.path(), &["restore", "-y", "t"], &env).await;
    assert_eq!(o.status.code(), Some(0), "stderr {:?}", err(&o));
    assert!(
        out(&o).contains(&format!("restored: a.torrent -> o/m ({INFOHASH})")),
        "{:?}",
        out(&o)
    );

    // The site's error answer is one failed file and a non-zero exit.
    Mock::given(method("POST"))
        .and(path("/api/torrents/restore"))
        .respond_with(
            ResponseTemplate::new(500).set_body_json(serde_json::json!({"error": "boom"})),
        )
        .mount(&site)
        .await;
    let o = pf_async(dir.path(), &["restore", "-y", "t"], &env).await;
    fails_with(&o, 1, "1 of 1 .torrent file(s) could not be restored");
    assert!(out(&o).contains("error (500): a.torrent"), "{:?}", out(&o));
}

#[test]
fn seed_mode_checks() {
    let dir = tempfile::tempdir().unwrap();
    let cases: &[(&[&str], i32, &str)] = &[
        (&["seed"], 1, "give a repo (author/model)"),
        (&["seed", "o/m", "--budget", "1G"], 1, "--budget activates"),
        (&["seed", "--dir", "x"], 1, "require --budget"),
        (
            &["seed", "o/m", "--comfyui", "x"],
            1,
            "--comfyui can't be combined",
        ),
        (&["seed", INFOHASH], 1, "needs a folder"),
        (&["seed", INFOHASH, "nope"], 1, "nope is not a folder"),
        (
            &["seed", INFOHASH, ".", "--revision", "main"],
            1,
            "--revision can't be used",
        ),
        (
            &["seed", INFOHASH, ".", "--hf-cache"],
            1,
            "can't be combined",
        ),
        (&["seed", "--mine"], 2, "--upgrade"),
        (&["seed", "--budget", "lots"], 2, "--budget"),
    ];
    for (args, code, needle) in cases {
        fails_with(&pf(dir.path(), args, &[]), *code, needle);
    }
}

#[test]
fn smart_seed_and_work_argument_checks() {
    let dir = tempfile::tempdir().unwrap();
    let cases: &[(&[&str], i32, &str)] = &[
        (&["smart-seed"], 2, "--budget"),
        (&["smart-seed", "--budget", "lots"], 2, "use a size like"),
        (
            &["smart-seed", "--budget", "1G", "--max-up", "0"],
            2,
            "--max-up",
        ),
        (&["work", "--name", "bad name"], 2, "1 to 24 letters"),
        (&["work", "--connections", "9"], 2, "not in 1..=8"),
        (&["work", "--hashing-threads", "0"], 2, "--hashing-threads"),
        (&["work", "--max-download-rate", "0"], 2, "positive number"),
        // No key and no terminal: refuses before leasing anything.
        (&["work", "--once"], 1, "no terminal for prompts"),
    ];
    for (args, code, needle) in cases {
        fails_with(&pf(dir.path(), args, &[]), *code, needle);
    }
}

#[test]
fn every_command_has_help() {
    let dir = tempfile::tempdir().unwrap();
    for cmd in [
        "download",
        "seed",
        "submit",
        "work",
        "smart-seed",
        "restore",
        "index",
        "find-model",
        "dedupe",
        "origin",
        "keep",
    ] {
        let o = pf(dir.path(), &[cmd, "--help"], &[]);
        assert_eq!(o.status.code(), Some(0), "{cmd}: {:?}", err(&o));
        assert!(out(&o).contains("Usage: pf"), "{cmd}: {:?}", out(&o));
    }
}
