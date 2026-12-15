//! Shared bench inputs: deterministic bytes and temp files, no network.
#![allow(dead_code)]

use std::io::Write;
use std::path::{Path, PathBuf};

pub const MIB: usize = 1 << 20;

/// Deterministic pseudo-random bytes (xorshift64), so runs hash the same input.
pub fn bytes(len: usize, seed: u64) -> Vec<u8> {
    // Odd and distinct per seed (seed | 1 alone maps 100 and 101 to the same stream).
    let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        out.extend_from_slice(&s.to_le_bytes());
    }
    out.truncate(len);
    out
}

/// Write `len` deterministic bytes to `dir/name`, in 4 MiB pieces to keep memory flat.
pub fn file(dir: &Path, name: &str, len: usize, seed: u64) -> PathBuf {
    let path = dir.join(name);
    let mut f = std::fs::File::create(&path).expect("create bench file");
    let chunk = bytes(4 * MIB, seed);
    let mut left = len;
    while left > 0 {
        let n = left.min(chunk.len());
        f.write_all(&chunk[..n]).expect("write bench file");
        left -= n;
    }
    f.sync_all().expect("sync bench file");
    path
}
