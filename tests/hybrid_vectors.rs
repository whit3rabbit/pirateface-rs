//! The hybrid builder against the spec's golden vector and the Python reference builder's output for
//! the same fixture folders (hashes recorded from upstream seed/hybrid.py).

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::io::Cursor;
use std::path::Path;

use pirateface::torrent::TorrentMeta;
use pirateface::torrent::hybrid::{Options, Source, build, build_from, piece_length};
use sha2::{Digest, Sha256};

fn trackers() -> Vec<String> {
    vec![
        "udp://tracker.pirateface.co:6969/announce".into(),
        "http://tracker.pirateface.co:6969/announce".into(),
    ]
}

fn mem(path: &[&str], data: Vec<u8>) -> Source {
    Source {
        path: path.iter().map(|s| s.to_string()).collect(),
        open: Box::new(move || Ok(Box::new(Cursor::new(data.clone())))),
    }
}

#[test]
fn spec_golden_vector() {
    let sources = vec![
        mem(&["a.txt"], b"hello".to_vec()),
        mem(&["a", "b"], vec![b'x'; 16385]),
    ];
    let built = build_from(
        "golden",
        sources,
        &trackers(),
        256 * 1024,
        Options::default(),
    )
    .unwrap();
    assert_eq!(built.info.len(), 442);
    assert_eq!(built.v1, "d43217e5af66216a8e48ce8c10d05fd9d2aa1909");
    assert_eq!(
        built.v2,
        "d32a8c1e6387e894af6f1edea849b007500cd690e549a847f52abc1355b2df98"
    );
}

const FILES: [(&str, usize); 6] = [
    ("big.bin", 3 * 262144 + 5000),
    ("exact.bin", 262144),
    ("sub/dir/small.txt", 100),
    ("empty.txt", 0),
    ("two_blocks.bin", 16384 * 2 + 1),
    ("B.txt", 7),
];

fn fixture(base: &Path) -> std::path::PathBuf {
    let root = base.join("fixture");
    for (rel, size) in FILES {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let seed = rel.len();
        std::fs::write(
            &p,
            (0..size)
                .map(|i| ((i * 31 + seed) % 251) as u8)
                .collect::<Vec<_>>(),
        )
        .unwrap();
    }
    root
}

#[test]
fn matches_python_reference_multi_file() {
    let t = tempfile::tempdir().unwrap();
    let root = fixture(t.path());
    for threads in [1, 4] {
        let opts = Options {
            threads,
            keep_sums: true,
            ..Options::default()
        };
        let built = build(&root, None, &trackers(), None, opts).unwrap();
        assert_eq!(built.v1, "4da8898eda19f7932889d04c594efc7305a79994");
        assert_eq!(
            built.v2,
            "c35a6d0305c550ee248cd69ccc9a211d8af088a61985c4cf6fd5013deea53217"
        );
        assert_eq!(built.torrent.len(), 1474);
        assert_eq!(
            hex::encode(Sha256::digest(&built.torrent)),
            "c378775a33e78a20b5570941555c9329f2c9af15d530fdc8bafc43f87337239d"
        );
        assert_eq!(
            built.sums["B.txt"],
            "d0f167f37176e1bc03afe1b25ebf432a1cc9a9f4c8cc6c1623eef1b1d235ede1"
        );
        assert_eq!(
            built.sums["big.bin"],
            "857aafdec3b24824df43e272dfbd4d51463ce6052ce5b577e15d194f1e8fc840"
        );
        // Our own reader accepts it: pads dropped, sizes and both infohashes agree.
        let meta = TorrentMeta::parse(&built.torrent).unwrap();
        assert_eq!(
            (meta.info_hash_v1.as_str(), meta.info_hash_v2.as_deref()),
            (built.v1.as_str(), Some(built.v2.as_str()))
        );
        assert_eq!(meta.files.len(), FILES.len());
        assert_eq!(meta.file("big.bin").unwrap().size, 3 * 262144 + 5000);
    }
}

#[test]
fn matches_python_reference_single_file() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("single");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("only.bin"),
        (0..600000usize)
            .map(|i| ((i * 7) % 256) as u8)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let built = build(&root, None, &trackers(), None, Options::default()).unwrap();
    assert_eq!(built.v1, "9ff313c4d22ba098c173bca47b3ca2cd117b34f6");
    assert_eq!(
        built.v2,
        "d8007aac0fed86b97d0aa5620bf5aa434431d5c13e68c9a3fb501635b23b6c5a"
    );
    assert_eq!(
        hex::encode(Sha256::digest(&built.torrent)),
        "c53ccb0af8c102a3a0cea03586c7c49c32920f8b0896966847d85172743c852c"
    );
}

#[test]
fn resume_from_done_gives_the_same_torrent() {
    let t = tempfile::tempdir().unwrap();
    let root = fixture(t.path());
    let seen = std::sync::Mutex::new(std::collections::HashMap::new());
    let record = |p: &str, h: &pirateface::torrent::hybrid::FileHashed| {
        seen.lock().unwrap().insert(p.to_owned(), h.clone());
    };
    let first = build(
        &root,
        None,
        &trackers(),
        None,
        Options {
            on_file: Some(&record),
            ..Options::default()
        },
    )
    .unwrap();
    let mut done = seen.into_inner().unwrap();
    done.retain(|p, _| p != "big.bin");
    std::fs::write(root.join("exact.bin"), b"changed, but taken from `done`").unwrap();
    let again = build(
        &root,
        None,
        &trackers(),
        Some(262144),
        Options {
            done,
            ..Options::default()
        },
    )
    .unwrap();
    assert_eq!(first.torrent, again.torrent);
}

#[test]
fn piece_length_rule() {
    assert_eq!(piece_length(0), 1 << 18);
    assert_eq!(piece_length(2000 << 18), 1 << 18);
    assert_eq!(piece_length((2000 << 18) + 1), 1 << 19);
    assert_eq!(piece_length(1 << 50), 1 << 28);
}

#[test]
fn refuses_unsafe_and_colliding_paths() {
    let bad = |paths: &[&[&str]]| {
        let s = paths.iter().map(|p| mem(p, b"x".to_vec())).collect();
        build_from("n", s, &trackers(), 1 << 18, Options::default()).is_err()
    };
    assert!(bad(&[&[".."], &["ok"]]));
    assert!(
        bad(&[&["a"], &["a", "b"]]),
        "a file and a folder of the same name"
    );
    assert!(
        bad(&[&["Readme.md"], &["README.md"]]),
        "case-fold collision"
    );
    assert!(!bad(&[&["a"], &["b"]]));
}
