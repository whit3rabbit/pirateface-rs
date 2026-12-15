//! Area D: parsing and filesystem scans. The .torrent fixture, a many-file torrent, the cached index
//! shards, the gzip trust index and a dedupe scan, all built in temp folders.

#![allow(clippy::unwrap_used)]

mod common;

use std::collections::{BTreeSet, HashSet};
use std::hint::black_box;
use std::io::{Cursor, Read, Write};
use std::path::Path;

use criterion::{Criterion, criterion_group, criterion_main};
use pirateface::bencode::{self, Limits};
use pirateface::torrent::TorrentMeta;
use pirateface::torrent::hybrid::{self, Options, Source};

use common::bytes;

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/qwen3-0.6b.torrent"
);

fn many_file_torrent(n: usize) -> Vec<u8> {
    let sources = (0..n)
        .map(|i| {
            let data = bytes(100 + i % 50, i as u64 + 1);
            Source {
                path: vec![format!("d{:02}", i % 37), format!("f{i:05}.bin")],
                open: Box::new(move || {
                    Ok(Box::new(Cursor::new(data.clone())) as Box<dyn Read + Send>)
                }),
            }
        })
        .collect();
    let trackers = vec!["udp://tracker.invalid:1/announce".to_string()];
    hybrid::build_from("many", sources, &trackers, 1 << 18, Options::default())
        .unwrap()
        .torrent
}

fn torrent(c: &mut Criterion) {
    let fixture = std::fs::read(FIXTURE).unwrap();
    let many = many_file_torrent(5000);
    let many_meta = TorrentMeta::parse(&many).unwrap();
    let paths: Vec<String> = many_meta.files.iter().map(|f| f.path.clone()).collect();
    let mut g = c.benchmark_group("torrent");
    g.bench_function("parse_fixture", |b| {
        b.iter(|| black_box(TorrentMeta::parse(&fixture).unwrap()))
    });
    g.bench_function("decode_fixture", |b| {
        b.iter(|| black_box(bencode::decode(&fixture, Limits::default()).unwrap()))
    });
    g.bench_function("info_span_fixture", |b| {
        b.iter(|| black_box(bencode::info_span(&fixture, Limits::default()).unwrap()))
    });
    let value = bencode::decode(&fixture, Limits::default()).unwrap();
    g.bench_function("encode_fixture", |b| {
        b.iter(|| black_box(bencode::encode(&value)))
    });
    g.bench_function("parse_5000_files", |b| {
        b.iter(|| black_box(TorrentMeta::parse(&many).unwrap()))
    });
    g.bench_function("file_lookup_all_5000", |b| {
        b.iter(|| {
            for p in &paths {
                black_box(many_meta.file(p));
            }
        })
    });
    g.finish();
}

/// `days` shards of `per_day` lines each, plus empty removal lists.
fn shards(dir: &Path, days: usize, per_day: usize) {
    for d in 0..days {
        let date = format!("2026-01-{:02}", d + 1);
        let mut f = std::fs::File::create(dir.join(format!("{date}.txt"))).unwrap();
        for i in 0..per_day {
            let n = d * per_day + i;
            let hash = format!("{:040x}", n as u128 * 2_654_435_761 + 1);
            writeln!(
                f,
                "magnet:?xt=urn:btih:{hash}&dn=org{n}%2Fmodel-{n}&ws=https%3A%2F%2Fpirateface.co%2Fapi%2Fws%2Forg{n}%2Fmodel-{n}"
            )
            .unwrap();
        }
        std::fs::write(dir.join(format!("removed-{date}.txt")), b"").unwrap();
    }
}

fn index(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    shards(dir.path(), 4, 25_000);
    let hosts = BTreeSet::from(["pirateface.co".to_owned()]);
    let shards = pirateface::index::shards::lookup(dir.path(), &hosts, "org77777/model-77777");
    assert!(
        shards.resolve("org77777/model-77777").is_some(),
        "bench shard line must parse"
    );
    let mut g = c.benchmark_group("index");
    g.sample_size(10);
    g.bench_function("lookup_one_of_100k", |b| {
        b.iter(|| {
            black_box(pirateface::index::shards::lookup(
                dir.path(),
                &hosts,
                "org77777/model-77777",
            ))
        })
    });
    g.bench_function("parse_all_100k", |b| {
        b.iter(|| black_box(pirateface::index::shards::parse(dir.path(), &hosts)))
    });
    g.finish();
}

fn trust_index(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("idx.gz");
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut wanted = HashSet::new();
    for i in 0..200_000u64 {
        let digest = format!("{:064x}", i as u128 * 0x9E37_79B9_7F4A_7C15 + 7);
        if i % 20_000 == 0 {
            wanted.insert(digest.clone());
        }
        writeln!(
            enc,
            r#"{{"sha256":"{digest}","source":"hf","repo_or_tag":"org/m{i}","path":"model-{i}.safetensors","size":{i}}}"#
        )
        .unwrap();
    }
    std::fs::write(&path, enc.finish().unwrap()).unwrap();
    let mut g = c.benchmark_group("trust_index");
    g.sample_size(10);
    g.bench_function("load_200k_rows_10_wanted", |b| {
        b.iter(|| {
            let rows = pirateface::origin::load_index(&path, &wanted, &mut |_| {}).unwrap();
            assert_eq!(rows.len(), wanted.len());
            black_box(rows)
        })
    });
    g.finish();
}

#[cfg(unix)]
fn dedupe(c: &mut Criterion) {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("hub");
    // 8 distinct 8 MiB blobs, each in the shared store and hardlinked into 6 repos: an already
    // deduped cache, the common state on a second scan.
    for b in 0..8u64 {
        let data = bytes(8 << 20, 100 + b);
        let digest = hex::encode(Sha256::digest(&data));
        let store = root.join("blobs").join(&digest[..2]).join(&digest);
        std::fs::create_dir_all(store.parent().unwrap()).unwrap();
        std::fs::write(&store, &data).unwrap();
        for r in 0..6 {
            let blobs = root.join(format!("models--org--r{r}/blobs"));
            std::fs::create_dir_all(&blobs).unwrap();
            std::fs::hard_link(&store, blobs.join(&digest)).unwrap();
        }
        // One plain copy, so each size group has two inodes and is hashed.
        let copy = root.join("models--org--copy/blobs");
        std::fs::create_dir_all(&copy).unwrap();
        std::fs::write(copy.join(&digest), &data).unwrap();
    }
    let mut g = c.benchmark_group("dedupe");
    g.sample_size(10);
    g.bench_function("scan_8x8MiB_hardlinked_x6", |b| {
        b.iter(|| black_box(pirateface::dedupe::scan(&root).unwrap()))
    });
    g.finish();
}

#[cfg(not(unix))]
fn dedupe(_c: &mut Criterion) {}

criterion_group!(benches, torrent, index, trust_index, dedupe);
criterion_main!(benches);
