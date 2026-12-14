//! Metainfo parsing against a real Pirate Face .torrent, and refusal of listings that leave their folder.

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use pirateface::Error;
use pirateface::bencode::{Value, encode};
use pirateface::torrent::TorrentMeta;

const QWEN: &[u8] = include_bytes!("fixtures/qwen3-0.6b.torrent");

#[test]
fn real_site_torrent() {
    let m = TorrentMeta::parse(QWEN).unwrap();
    assert_eq!(m.name, "Qwen__Qwen3-0.6B");
    assert_eq!(m.info_hash_v1, "3cde64a976b4935500d86ba090b14cd47ffebfa7");
    assert_eq!(
        m.info_hash_v2.as_deref(),
        Some("64e23d3f3ef3c1353233eeab071a0ce2cb08b764aa29141462303b718753a977")
    );
    assert!(!m.single);
    let paths: Vec<_> = m.files.iter().map(|f| f.path.as_str()).collect();
    assert!(
        paths.contains(&"model.safetensors") && paths.contains(&"config.json"),
        "{paths:?}"
    );
    assert!(
        m.total_entries > m.files.len(),
        "pad entries are counted but not listed"
    );
    // Files start on piece boundaries in a padded hybrid torrent.
    assert!(m.files.iter().all(|f| f.offset % m.piece_length == 0));
    assert!(
        m.trackers
            .iter()
            .any(|t| t.contains("tracker.pirateface.co"))
    );
    let f = m.file("config.json").unwrap();
    assert_eq!(
        TorrentMeta::web_seed_url("https://pirateface.co/api/ws/Qwen/Qwen3-0.6B/abc/", &m, f),
        "https://pirateface.co/api/ws/Qwen/Qwen3-0.6B/abc/Qwen__Qwen3-0.6B/config.json"
    );
    let again = TorrentMeta::parse(&m.info_only_torrent()).unwrap();
    assert_eq!(again.info_hash_v1, m.info_hash_v1);
}

fn torrent_with(paths: &[&[&str]], attr: Option<&str>) -> Vec<u8> {
    let files = paths
        .iter()
        .map(|p| {
            let mut d = Value::dict([
                ("length", Value::Int(1)),
                (
                    "path",
                    Value::List(p.iter().map(|s| Value::str(s)).collect()),
                ),
            ]);
            if let (Some(a), Value::Dict(map)) = (attr, &mut d) {
                map.insert(b"attr".to_vec(), Value::str(a));
            }
            d
        })
        .collect();
    let info = Value::dict([
        ("files", Value::List(files)),
        ("name", Value::str("m")),
        ("piece length", Value::Int(16384)),
        ("pieces", Value::bytes(vec![0u8; 20])),
    ]);
    encode(&Value::dict([("info", info)]))
}

#[test]
fn refuses_unsafe_listings() {
    for bad in [
        &[&["..", "x"][..]][..],
        &[&["a\\b"][..]],
        &[&[][..]],
        &[&["A"][..], &["a"][..]],
        &[&["a"][..], &["a", "b"][..]],
        &[&["a\x1b[2Jb"][..]],
        &[&["dir\r", "x"][..]],
    ] {
        let err = TorrentMeta::parse(&torrent_with(bad, None)).unwrap_err();
        assert!(matches!(err, Error::Unsafe(_)), "{bad:?}: {err}");
    }
    let err = TorrentMeta::parse(&torrent_with(&[&["link"]], Some("l"))).unwrap_err();
    assert!(err.to_string().contains("symlink"));
}

#[test]
fn skips_pad_files() {
    let m = TorrentMeta::parse(&torrent_with(&[&["a"], &[".pad", "1"]], None)).unwrap();
    assert_eq!(m.files.len(), 1);
    let m = TorrentMeta::parse(&torrent_with(&[&["a"]], Some("p"))).unwrap();
    assert!(m.files.is_empty());
}

#[test]
fn refuses_oversized_and_garbage() {
    assert!(TorrentMeta::parse(&vec![b'd'; 5_000_000]).is_err());
    assert!(TorrentMeta::parse(b"<html>").is_err());
}

#[test]
fn refuses_sizes_that_overflow_offsets() {
    let file = |name: &str| {
        Value::dict([
            ("length", Value::Int(i64::MAX)),
            ("path", Value::List(vec![Value::str(name)])),
        ])
    };
    let info = Value::dict([
        ("files", Value::List(vec![file("a"), file("b"), file("c")])),
        ("name", Value::str("m")),
        ("piece length", Value::Int(16384)),
        ("pieces", Value::bytes(vec![0u8; 20])),
    ]);
    let err = TorrentMeta::parse(&encode(&Value::dict([("info", info)]))).unwrap_err();
    assert!(matches!(err, Error::Unsafe(_)), "{err}");
}
