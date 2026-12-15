//! Regression tests for bencode, torrent metainfo, hybrid builder, magnet, and download security.

#![allow(clippy::unwrap_used)]

mod common;

use std::collections::{BTreeMap, BTreeSet};

use pirateface::Error;
use pirateface::bencode::{Value, encode};
use pirateface::download::{Downloader, Request};
use pirateface::index::shards::web_seed_from;
use pirateface::torrent::hybrid::{self, merkle};
use pirateface::torrent::{Target, TorrentMeta};
use sha2::{Digest, Sha256};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn torrent_meta_rejects_pad_escape_single_symlink_long_name_and_v2_tree() {
    // 1. `.pad/../evil` without attr=p
    let files = vec![Value::dict([
        ("length", Value::Int(1)),
        (
            "path",
            Value::List(vec![
                Value::str(".pad"),
                Value::str(".."),
                Value::str("evil"),
            ]),
        ),
    ])];
    let bad_pad = encode(&Value::dict([(
        "info",
        Value::dict([
            ("files", Value::List(files)),
            ("name", Value::str("m")),
            ("piece length", Value::Int(16384)),
            ("pieces", Value::bytes(vec![0u8; 20])),
        ]),
    )]));
    assert!(matches!(
        TorrentMeta::parse(&bad_pad),
        Err(Error::Unsafe(_))
    ));

    // 2. Single-file torrent with attr=l symlink
    let single_link = encode(&Value::dict([(
        "info",
        Value::dict([
            ("attr", Value::str("l")),
            ("length", Value::Int(10)),
            ("name", Value::str("link")),
            ("piece length", Value::Int(16384)),
            ("pieces", Value::bytes(vec![0u8; 20])),
        ]),
    )]));
    assert!(matches!(
        TorrentMeta::parse(&single_link),
        Err(Error::Unsafe(_))
    ));

    // 3. Name > 4096 bytes or containing '/'
    let long_name = encode(&Value::dict([(
        "info",
        Value::dict([
            ("length", Value::Int(1)),
            ("name", Value::str(&"a".repeat(4097))),
            ("piece length", Value::Int(16384)),
            ("pieces", Value::bytes(vec![0u8; 20])),
        ]),
    )]));
    assert!(matches!(
        TorrentMeta::parse(&long_name),
        Err(Error::Unsafe(_))
    ));

    let slash_name = encode(&Value::dict([(
        "info",
        Value::dict([
            ("length", Value::Int(1)),
            ("name", Value::str("a/b")),
            ("piece length", Value::Int(16384)),
            ("pieces", Value::bytes(vec![0u8; 20])),
        ]),
    )]));
    assert!(matches!(
        TorrentMeta::parse(&slash_name),
        Err(Error::Unsafe(_))
    ));

    // 4. Hybrid torrent with benign v1 files list but malicious v2 file tree
    let leaf = Value::dict([
        ("length", Value::Int(1)),
        ("pieces root", Value::bytes(vec![1u8; 32])),
    ]);
    let evil_tree = Value::Dict(BTreeMap::from([(
        b"..".to_vec(),
        Value::Dict(BTreeMap::from([(
            b"pwn".to_vec(),
            Value::Dict(BTreeMap::from([(Vec::new(), leaf)])),
        )])),
    )]));
    let hybrid_evil = encode(&Value::dict([(
        "info",
        Value::dict([
            ("file tree", evil_tree),
            (
                "files",
                Value::List(vec![Value::dict([
                    ("length", Value::Int(1)),
                    ("path", Value::List(vec![Value::str("ok.bin")])),
                ])]),
            ),
            ("meta version", Value::Int(2)),
            ("name", Value::str("m")),
            ("piece length", Value::Int(16384)),
            ("pieces", Value::bytes(vec![0u8; 20])),
        ]),
    )]));
    assert!(matches!(
        TorrentMeta::parse(&hybrid_evil),
        Err(Error::Unsafe(_))
    ));

    // 5. Duplicate identical file path
    let f = Value::dict([
        ("length", Value::Int(1)),
        ("path", Value::List(vec![Value::str("dup.bin")])),
    ]);
    let dup = encode(&Value::dict([(
        "info",
        Value::dict([
            ("files", Value::List(vec![f.clone(), f])),
            ("name", Value::str("m")),
            ("piece length", Value::Int(16384)),
            ("pieces", Value::bytes(vec![0u8; 20])),
        ]),
    )]));
    assert!(matches!(TorrentMeta::parse(&dup), Err(Error::Unsafe(_))));

    // 6. Control chars in info.name are escaped in the error message
    let ansi_name = encode(&Value::dict([(
        "info",
        Value::dict([
            ("length", Value::Int(1)),
            ("name", Value::str("bad\x1b[2Jname")),
            ("piece length", Value::Int(16384)),
            ("pieces", Value::bytes(vec![0u8; 20])),
        ]),
    )]));
    let err = TorrentMeta::parse(&ansi_name).unwrap_err().to_string();
    assert!(!err.chars().any(char::is_control), "{err:?}");
}

#[test]
fn target_parse_and_hybrid_bounds() {
    // Multibyte UTF-8 straddling byte 8 must not panic.
    assert!(Target::parse("aééééé").is_err());
    assert!(Target::parse("éééééé").is_err());

    let err = hybrid::build_from(
        "bad/name",
        vec![hybrid::Source {
            path: vec!["a.bin".into()],
            open: Box::new(|| Ok(Box::new(&b"x"[..]))),
        }],
        &["https://example.invalid/announce".into()],
        16384,
        hybrid::Options::default(),
    )
    .err()
    .unwrap();
    assert!(matches!(err, Error::Unsafe(_)));

    let err = hybrid::build_from(
        "ok",
        vec![hybrid::Source {
            path: vec!["a.bin".into()],
            open: Box::new(|| Ok(Box::new(&b"x"[..]))),
        }],
        &["https://example.invalid/announce".into()],
        1u64 << 40,
        hybrid::Options::default(),
    )
    .err()
    .unwrap();
    assert!(matches!(err, Error::Invalid(_)));

    // Non-power-of-two width in merkle_width must not panic.
    let _ = merkle::merkle_width(&[merkle::ZERO; 3], merkle::ZERO, 3);
    let _ = merkle::piece_pad(usize::MAX);
}

#[tokio::test]
async fn listing_rejects_bad_sha_and_local_dir_blocks_reserved_cache_and_private_repos() {
    let dir = tempfile::tempdir().unwrap();
    let site = MockServer::start().await;
    let hf = MockServer::start().await;

    // Listing with a 40-hex sha1 instead of 64-hex sha256 must not downgrade verification.
    let info = Value::dict([
        ("length", Value::Int(4)),
        ("name", Value::str("w.bin")),
        ("piece length", Value::Int(16384)),
        ("pieces", Value::bytes(vec![0u8; 20])),
    ]);
    let torrent = encode(&Value::dict([("info", info)]));
    let v1 = TorrentMeta::parse(&torrent).unwrap().info_hash_v1;
    Mock::given(path("/api/torrents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "repoId": "org/model",
            "revision": COMMIT,
            "hf": false,
            "magnet": format!("magnet:?xt=urn:btih:{v1}"),
            "torrent": "/api/torrents/m.torrent",
            "files": [{"path": "w.bin", "sha256": "ab".repeat(20)}]
        })))
        .mount(&site)
        .await;
    Mock::given(path("/api/torrents/m.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(torrent))
        .mount(&site)
        .await;
    let dl = Downloader::new(common::config(&site.uri(), &hf.uri(), dir.path())).unwrap();
    assert!(dl.site().listed("org/model").await.unwrap().is_none());

    // Private HF repo never queries or rescues on Pirate Face.
    let site2 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/torrents"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&site2)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/rescue"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&site2)
        .await;
    let body = b"secret-weights";
    let sha = hex::encode(Sha256::digest(body));
    Mock::given(path("/api/models/org/priv/revision/main"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "sha": COMMIT,
            "private": true,
            "gated": false,
            "siblings": [{"rfilename": "w.bin", "size": body.len(), "lfs": {"sha256": sha, "size": body.len()}}]
        })))
        .mount(&hf)
        .await;
    Mock::given(path(format!("/org/priv/resolve/{COMMIT}/w.bin")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body.to_vec()))
        .mount(&hf)
        .await;
    let mut cfg = common::config(&site2.uri(), &hf.uri(), dir.path());
    cfg.no_rescue = false;
    let dl2 = Downloader::new(cfg).unwrap();
    let out = dl2
        .download(&Request {
            repo: "org/priv".into(),
            ..Request::default()
        })
        .await
        .unwrap();
    assert_eq!(out.files.len(), 1);
    site2.verify().await;

    // Gated repo with public README.md at siblings[0] must probe weight file and refuse.
    Mock::given(path("/api/models/org/gated/revision/main"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "sha": COMMIT,
            "private": false,
            "gated": "auto",
            "siblings": [
                {"rfilename": "README.md", "size": 4},
                {"rfilename": "model.safetensors", "size": 4, "lfs": {"sha256": "aa".repeat(32), "size": 4}}
            ]
        })))
        .mount(&hf)
        .await;
    Mock::given(method("HEAD"))
        .and(path(format!("/org/gated/resolve/{COMMIT}/README.md")))
        .respond_with(ResponseTemplate::new(200))
        .mount(&hf)
        .await;
    Mock::given(method("HEAD"))
        .and(path(format!(
            "/org/gated/resolve/{COMMIT}/model.safetensors"
        )))
        .respond_with(ResponseTemplate::new(403))
        .mount(&hf)
        .await;
    let err = dl2
        .plan(&Request {
            repo: "org/gated".into(),
            ..Request::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(err, Error::LicenseRequired(_)), "{err}");

    // `--local-dir` refuses files colliding with `.cache/huggingface/`.
    Mock::given(path("/api/models/org/coll/revision/main"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "sha": COMMIT,
            "siblings": [{"rfilename": ".cache/huggingface/download/x.metadata", "size": 1}]
        })))
        .mount(&hf)
        .await;
    let err = dl2
        .download(&Request {
            repo: "org/coll".into(),
            local_dir: Some(dir.path().join("out")),
            ..Request::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Unsafe(_)), "{err}");

    // `web_seed_from` rejects HTTP downgrade on pirateface.co and userinfo.
    let hosts = BTreeSet::from(["pirateface.co".into(), "mirror.test".into()]);
    let ih = "fd55f4db710a8b485d1cbc9fdf251e3e66291c23";
    assert!(
        web_seed_from(
            &[
                ("xt".into(), format!("urn:btih:{ih}")),
                ("ws".into(), "http://pirateface.co/api/ws/a/b".into())
            ],
            &hosts
        )
        .is_none()
    );
    assert!(
        web_seed_from(
            &[
                ("xt".into(), format!("urn:btih:{ih}")),
                (
                    "ws".into(),
                    "https://user:pass@mirror.test/api/ws/a/b".into()
                )
            ],
            &hosts
        )
        .is_none()
    );
    let _ = path_regex("^$");
}
