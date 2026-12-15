//! Area A: hashing throughput. Raw digests, one big file through `hash_file`, and `build_from` over
//! one large file versus many files at 1 and 4 threads. Offline: memory buffers and temp files.

#![allow(clippy::unwrap_used)]

mod common;

use std::hint::black_box;
use std::io::{Cursor, Read};

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use pirateface::torrent::hybrid::{self, Options, Source, merkle};
use sha1::Sha1;
use sha2::{Digest, Sha256};

use common::{MIB, bytes, file};

const BIG: usize = 256 * MIB;

fn raw(c: &mut Criterion) {
    let data = bytes(64 * MIB, 1);
    let mut g = c.benchmark_group("raw");
    g.throughput(Throughput::Bytes(data.len() as u64));
    g.sample_size(10);
    g.bench_function("sha256_64MiB", |b| {
        b.iter(|| black_box(Sha256::digest(&data)))
    });
    g.bench_function("sha1_64MiB", |b| b.iter(|| black_box(Sha1::digest(&data))));
    g.finish();
}

fn hash_file(c: &mut Criterion) {
    let data = bytes(BIG, 2);
    let mut g = c.benchmark_group("hash_file");
    g.throughput(Throughput::Bytes(BIG as u64));
    g.sample_size(10);
    for plen in [4 * MIB as u64, 32 * MIB as u64] {
        let pad = merkle::piece_pad(plen as usize / merkle::BLOCK);
        for keep_sum in [false, true] {
            let id = format!("mem_256MiB_plen{}M_sum{keep_sum}", plen >> 20);
            g.bench_function(id, |b| {
                b.iter(|| {
                    let mut r = Cursor::new(&data);
                    black_box(hybrid::hash_file(&mut r, plen, pad, false, keep_sum, None).unwrap())
                })
            });
        }
    }
    g.finish();
}

fn sources(paths: &[std::path::PathBuf]) -> Vec<Source> {
    paths
        .iter()
        .map(|p| {
            let p = p.clone();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            Source {
                path: vec![name],
                open: Box::new(move || {
                    Ok(Box::new(std::fs::File::open(&p)?) as Box<dyn Read + Send>)
                }),
            }
        })
        .collect()
}

fn build(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    let one = vec![file(dir.path(), "one.bin", BIG, 3)];
    let many: Vec<_> = (0..16)
        .map(|i| file(dir.path(), &format!("part{i:02}.bin"), BIG / 16, 10 + i))
        .collect();
    // Warm the page cache so the bench measures hashing, not the first disk read.
    for p in one.iter().chain(&many) {
        std::fs::read(p).unwrap();
    }
    let trackers = vec!["udp://tracker.invalid:1/announce".to_string()];
    let plen = 4 * MIB as u64;
    let mut g = c.benchmark_group("build_from");
    g.throughput(Throughput::Bytes(BIG as u64));
    g.sample_size(10);
    for (label, set) in [("1x256MiB", &one), ("16x16MiB", &many)] {
        for threads in [1, 4] {
            g.bench_function(format!("{label}_t{threads}_sums"), |b| {
                b.iter(|| {
                    let opts = Options {
                        threads,
                        keep_sums: true,
                        ..Options::default()
                    };
                    black_box(
                        hybrid::build_from("bench", sources(set), &trackers, plen, opts).unwrap(),
                    )
                })
            });
        }
    }
    g.finish();
}

fn sha256_file(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    let p = file(dir.path(), "f.bin", BIG, 4);
    std::fs::read(&p).unwrap();
    let mut g = c.benchmark_group("util_hash");
    g.throughput(Throughput::Bytes(BIG as u64));
    g.sample_size(10);
    g.bench_function("sha256_file_256MiB", |b| {
        b.iter(|| black_box(pirateface::util::hash::sha256_file(&p).unwrap()))
    });
    g.finish();
}

criterion_group!(benches, raw, hash_file, build, sha256_file);
criterion_main!(benches);
