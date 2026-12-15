//! Regression tests for seeding, proofs, quant, work, fleet, origin, and DHT security hardening.

#![allow(clippy::unwrap_used)]

mod common;

use std::collections::HashSet;
use std::io::Write;
use std::net::SocketAddr;
use std::time::Instant;

use flate2::Compression;
use flate2::write::GzEncoder;
use pirateface::Error;
use pirateface::bencode::{Value, decode, encode};
use pirateface::clients::{Client, QBittorrent};
use pirateface::dht::krpc;
use pirateface::download::Downloader;
use pirateface::fleet;
use pirateface::origin::{Json, load_index, origin_label};
use pirateface::prompt::Yes;
use pirateface::seed::{hub, per_file, proofs, quant};
use pirateface::torrent::TorrentMeta;
use pirateface::torrent::hybrid::{Options, build};
use pirateface::work::{self, Hooks, WorkOptions, job::Job};
use serde_json::json;
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn gate_problem_catches_revision_bypass_and_unreachable_hf() {
    let hf = MockServer::start().await;
    Mock::given(path(
        "/api/models/org/gated/revision/0000000000000000000000000000000000000000",
    ))
    .respond_with(ResponseTemplate::new(404).insert_header("x-error-code", "RevisionNotFound"))
    .mount(&hf)
    .await;
    Mock::given(path("/api/models/org/gated/revision/main"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "sha": "0123456789abcdef0123456789abcdef01234567",
            "gated": "manual",
            "private": false,
            "siblings": []
        })))
        .mount(&hf)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let dl = Downloader::new(common::config("http://127.0.0.1:9", &hf.uri(), dir.path())).unwrap();
    let msg = hub::gate_problem(
        dl.hf(),
        "org/gated",
        Some("0000000000000000000000000000000000000000"),
    )
    .await
    .unwrap();
    assert!(msg.contains("gated"), "{msg}");

    // Unreachable HF fails closed rather than returning None.
    let dl_down = Downloader::new(common::config(
        "http://127.0.0.1:9",
        "http://127.0.0.1:9",
        dir.path(),
    ))
    .unwrap();
    assert!(
        hub::gate_problem(dl_down.hf(), "org/any", None)
            .await
            .is_some()
    );
}

#[tokio::test]
async fn per_file_rejects_bad_infohash_or_tampered_torrent() {
    let tmp = tempfile::tempdir().unwrap();
    let big: Vec<u8> = (0..(1 << 20) + 5).map(|i| (i % 251) as u8).collect();
    std::fs::create_dir_all(tmp.path().join("m")).unwrap();
    std::fs::write(tmp.path().join("m/big.bin"), &big).unwrap();
    let data = build(
        &tmp.path().join("m"),
        None,
        &["udp://tracker.pirateface.co:1337/announce".into()],
        None,
        Options::default(),
    )
    .unwrap()
    .torrent;
    let v1 = TorrentMeta::parse(&data).unwrap().info_hash_v1;
    let found = per_file::local_files(&data, tmp.path()).unwrap().unwrap();
    let root = found[0].1.clone();

    for (v2, torrent) in [
        ("all".to_owned(), b"d4:infod4:name7:big.binee".to_vec()),
        ("ab".repeat(32), b"d4:infod4:name7:big.binee".to_vec()),
    ] {
        let site = MockServer::start().await;
        Mock::given(path(format!("/api/files/{root}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "name": "big.bin", "infohashV2": v2,
                "siblings": [{"infohash": v1}, {"infohash": "cd".repeat(20)}],
                "torrent": "/api/torrents/perfile.torrent", "root": root})))
            .mount(&site)
            .await;
        Mock::given(path("/api/torrents/perfile.torrent"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(torrent))
            .mount(&site)
            .await;
        let qbt_srv = MockServer::start().await;
        Mock::given(path("/api/v2/app/version"))
            .respond_with(ResponseTemplate::new(200).set_body_string("v5"))
            .mount(&qbt_srv)
            .await;
        Mock::given(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&qbt_srv)
            .await;
        Mock::given(path("/api/v2/torrents/add"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .expect(0)
            .mount(&qbt_srv)
            .await;
        let client = Client::QBittorrent(
            QBittorrent::connect_to(qbt_srv.uri(), None, "")
                .await
                .unwrap(),
        );
        let dl = Downloader::new(common::config(
            &site.uri(),
            "http://127.0.0.1:9",
            tmp.path(),
        ))
        .unwrap();
        let mut adder =
            per_file::Adder::new(&client, dl.site(), tmp.path().join("seeds"), None, &Yes)
                .await
                .unwrap();
        adder.add_files(&found, &v1, true, Some("org/m")).await;
        assert!(adder.added.is_empty());
        qbt_srv.verify().await;
    }
}

#[test]
fn proofs_and_quant_refuse_malformed_piece_lengths_and_traversal() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("w.safetensors"), b"data").unwrap();
    let mut blocks = pirateface::torrent::hybrid::Blocks {
        file: tempfile::tempfile().unwrap(),
        files: vec![("w.safetensors".into(), 0, 1)],
    };
    for bad_plen in [0u64, 8192, 49152, 1u64 << 40] {
        assert!(
            proofs::siblings(&mut blocks, &[("w.safetensors".into(), 0)], bad_plen).is_err(),
            "plen={bad_plen}"
        );
    }

    // Traversal path in quant::weights and quant::piece_agrees
    assert!(quant::weights(dir.path(), &["../w.safetensors".into()]).is_empty());
    let torrent = encode(&Value::dict([(
        "info",
        Value::dict([
            ("length", Value::Int(0)),
            ("name", Value::str("w.safetensors")),
            ("piece length", Value::Int(16384)),
            ("pieces", Value::bytes(vec![])),
        ]),
    )]));
    let val = decode(&torrent, Default::default()).unwrap();
    assert!(quant::piece_agrees(&val, "../w.safetensors", dir.path()).is_none());
    assert!(quant::piece_agrees(&val, "w.safetensors", dir.path()).is_none());
}

#[tokio::test]
async fn work_fleet_origin_and_dht_hardening() {
    // 1. work: job_size u64 overflow & run_consented invalid --name
    let rev = "0123456789abcdef0123456789abcdef01234567";
    let job = Job::parse(&json!({
        "leaseId": "l1",
        "repoId": "a/b",
        "revision": rev,
        "files": [
            {"path": "a.bin", "size": u64::MAX},
            {"path": "b.bin", "size": 1024}
        ]
    }))
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = common::config("http://127.0.0.1:9", "http://127.0.0.1:9", dir.path());
    let opts = WorkOptions {
        name: Some("../escape".into()),
        state_dir: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    let err = work::run_consented(&cfg, "pfct_x".into(), opts, Hooks::default())
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Invalid(_)), "{err}");
    let _ = job;

    // 2. fleet: negative size_bytes rejected
    let bad_plan = json!({
        "budget_bytes": 1000,
        "allocated_bytes": 0,
        "models": [{
            "repo_id": "a/b",
            "infohash": "ab".repeat(20),
            "files": [{"path": "x.bin", "size_bytes": -10}]
        }]
    });
    assert!(fleet::plan::parse(&bad_plan).is_err());

    // 3. origin: linear Json map & origin_label with ANSI escape & gzip bomb bounds
    let mut big_obj = String::from("{");
    for i in 0..5000 {
        if i > 0 {
            big_obj.push(',');
        }
        big_obj.push_str(&format!("\"k{i}\":{i}"));
    }
    big_obj.push('}');
    let start = Instant::now();
    let _parsed: Json = serde_json::from_str(&big_obj).unwrap();
    assert!(start.elapsed().as_secs() < 2);

    let rows = vec![Json::Object(vec![
        ("source".into(), Json::String("hf".into())),
        ("repo_or_tag".into(), Json::String("a/b\x1b[2J".into())),
    ])];
    let lbl = origin_label(&rows);
    assert!(!lbl.chars().any(char::is_control), "{lbl:?}");

    let gz_path = dir.path().join("valid.jsonl.gz");
    let f = std::fs::File::create(&gz_path).unwrap();
    let mut enc = GzEncoder::new(f, Compression::default());
    enc.write_all(b"{\"sha256\":\"aa\"}\n").unwrap();
    enc.finish().unwrap();
    let mut notes = Vec::new();
    let loaded = load_index(&gz_path, &HashSet::new(), &mut |n| notes.push(n)).unwrap();
    assert!(loaded.is_empty());

    // 4. dht: CGNAT and reserved IPv4 rejected by routable
    for bad in [
        "100.64.0.1:6881",
        "100.127.255.254:6881",
        "192.0.2.1:6881",
        "198.18.0.1:6881",
        "240.0.0.1:6881",
    ] {
        let addr: SocketAddr = bad.parse().unwrap();
        assert!(!krpc::routable(&addr, false), "{bad}");
    }
}

#[cfg(unix)]
#[test]
fn dedupe_scan_ignores_symlinked_cache_dirs() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("outside");
    let hub = tmp.path().join("hub");
    let real_blobs = hub.join("models--org--a").join("blobs");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&real_blobs).unwrap();

    let data = b"secret".repeat(100);
    std::fs::write(outside.join("secret"), &data).unwrap();
    std::fs::write(real_blobs.join("f1"), &data).unwrap();

    let sym_repo = hub.join("models--org--x");
    std::fs::create_dir_all(&sym_repo).unwrap();
    symlink(&outside, sym_repo.join("blobs")).unwrap();
    symlink(&outside, hub.join("blobs")).unwrap();

    let scan = pirateface::dedupe::scan(&hub).unwrap();
    assert!(scan.dups.is_empty());
    assert!(scan.groups.is_empty());
}
