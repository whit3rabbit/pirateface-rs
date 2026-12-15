//! Area B: download I/O. `hf::fetch::fetch_to` against a local HTTP server that streams 256 MiB in
//! 16 KiB writes, the post-download verify, and the swarm-path copy. Loopback only.

#![allow(clippy::unwrap_used)]

mod common;

use std::hint::black_box;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use pirateface::hf::fetch::{fetch_hashed, fetch_to};
use pirateface::util::hash::{Fingerprint, verify_file};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use common::{MIB, bytes, file};

const SIZE: usize = 256 * MIB;

/// A minimal HTTP/1.1 server: every request gets the whole body, written 16 KiB at a time.
async fn serve(body: Arc<Vec<u8>>) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let body = body.clone();
            tokio::spawn(async move {
                let mut req = [0u8; 4096];
                let _ = sock.read(&mut req).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                if sock.write_all(head.as_bytes()).await.is_err() {
                    return;
                }
                for chunk in body.chunks(16 * 1024) {
                    if sock.write_all(chunk).await.is_err() {
                        return;
                    }
                }
                let _ = sock.shutdown().await;
            });
        }
    });
    addr
}

fn download(c: &mut Criterion) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let body = Arc::new(bytes(SIZE, 5));
    let fp = Fingerprint::Sha256(hex::encode(Sha256::digest(body.as_slice())));
    let addr = rt.block_on(serve(body));
    let url = format!("http://{addr}/blob");
    let client = reqwest::Client::new();
    let dir = tempfile::tempdir().unwrap();
    let tmp = dir.path().join("blob.part");
    let mut g = c.benchmark_group("download");
    g.throughput(Throughput::Bytes(SIZE as u64));
    g.sample_size(10);
    g.bench_function("fetch_to_256MiB", |b| {
        b.iter(|| {
            let _ = std::fs::remove_file(&tmp);
            rt.block_on(fetch_to(
                || client.get(&url),
                &tmp,
                Some(SIZE as u64),
                Duration::from_secs(30),
                &|_| {},
                &CancellationToken::new(),
            ))
            .unwrap();
        })
    });
    g.bench_function("fetch_then_verify_256MiB", |b| {
        b.iter(|| {
            let _ = std::fs::remove_file(&tmp);
            rt.block_on(fetch_to(
                || client.get(&url),
                &tmp,
                Some(SIZE as u64),
                Duration::from_secs(30),
                &|_| {},
                &CancellationToken::new(),
            ))
            .unwrap();
            assert!(verify_file(&tmp, &fp).unwrap());
        })
    });
    g.bench_function("fetch_hashed_256MiB", |b| {
        b.iter(|| {
            let _ = std::fs::remove_file(&tmp);
            let digest = rt
                .block_on(fetch_hashed(
                    || client.get(&url),
                    &tmp,
                    Some(SIZE as u64),
                    Duration::from_secs(30),
                    &|_| {},
                    &CancellationToken::new(),
                    Some(fp.hasher(SIZE as u64)),
                    true,
                ))
                .unwrap();
            assert_eq!(digest.as_deref(), Some(fp.hex()));
        })
    });
    g.finish();
}

fn local(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    let src = file(dir.path(), "src.bin", SIZE, 6);
    std::fs::read(&src).unwrap();
    let dest = dir.path().join("dest.bin");
    let fp = Fingerprint::Sha256(pirateface::util::hash::sha256_file(&src).unwrap());
    let mut g = c.benchmark_group("local");
    g.throughput(Throughput::Bytes(SIZE as u64));
    g.sample_size(10);
    g.bench_function("verify_file_256MiB", |b| {
        b.iter(|| assert!(verify_file(&src, &fp).unwrap()))
    });
    g.bench_function("copy_with_sha256_256MiB", |b| {
        b.iter(|| {
            let mut h = Sha256::new();
            let n = pirateface::util::atomic::copy_with(&src, &dest, |d| h.update(d)).unwrap();
            black_box((n, h.finalize()))
        })
    });
    g.finish();
}

criterion_group!(benches, download, local);
criterion_main!(benches);
