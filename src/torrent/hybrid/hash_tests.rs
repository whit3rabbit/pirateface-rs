//! Batched hashing against a reference computed block by block, across batch boundaries, a short
//! tail, readers that return odd-sized reads, and the checkpoint rule (`on_piece` never sees the stream
//! past the piece it reports).

use std::io::Read;

use sha1::Sha1;
use sha2::{Digest, Sha256};

use super::*;
use crate::torrent::hybrid::merkle::piece_pad;

fn data(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect()
}

/// Reads at most `step` bytes per call and counts what it has handed out.
struct Dribble<'a> {
    data: &'a [u8],
    at: usize,
    step: usize,
}

impl Read for Dribble<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(self.step).min(self.data.len() - self.at);
        buf[..n].copy_from_slice(&self.data[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

fn reference(d: &[u8], plen: usize) -> FileHashed {
    let per_piece = plen / BLOCK;
    let leaves: Vec<Hash> = d.chunks(BLOCK).map(|b| Sha256::digest(b).into()).collect();
    let mut v1 = Vec::new();
    for piece in d.chunks(plen) {
        v1.extend_from_slice(&Sha1::digest(piece));
    }
    let roots: Vec<Hash> = leaves
        .chunks(per_piece)
        .map(|l| merkle_width(l, ZERO, per_piece))
        .collect();
    let (root, layer) = if d.len() > plen {
        (Some(merkle(&roots, piece_pad(per_piece))), roots.concat())
    } else {
        (Some(merkle(&leaves, ZERO)), Vec::new())
    };
    FileHashed {
        size: d.len() as u64,
        root,
        layer,
        v1_pieces: v1,
        sha256: Some(hex::encode(Sha256::digest(d))),
    }
}

#[test]
fn batches_match_block_by_block() {
    let plen = 1 << 18;
    let pad = piece_pad(plen / BLOCK);
    // Over two batches, ending mid-block; and exactly one batch.
    for len in [2 * BATCH + 5 * BLOCK + 77, BATCH, 3 * BLOCK + 1] {
        let d = data(len);
        let want = reference(&d, plen);
        for step in [usize::MAX, 7_001] {
            let mut r = Dribble {
                data: &d,
                at: 0,
                step,
            };
            let got = hash_file(&mut r, plen as u64, pad, false, true, None).unwrap();
            assert_eq!(got, want, "len {len} step {step}");
        }
    }
}

#[test]
fn on_piece_never_sees_the_stream_ahead() {
    let plen = 1 << 18;
    let pad = piece_pad(plen / BLOCK);
    let d = data(2 * BATCH + 3 * plen / 2);
    let want = reference(&d, plen);
    let consumed = std::cell::Cell::new(0usize);
    struct Counted<'a, 'b>(Dribble<'a>, &'b std::cell::Cell<usize>);
    impl Read for Counted<'_, '_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.0.read(buf)?;
            self.1.set(self.1.get() + n);
            Ok(n)
        }
    }
    let mut r = Counted(
        Dribble {
            data: &d,
            at: 0,
            step: 10_000,
        },
        &consumed,
    );
    let mut seen = Vec::new();
    let mut cb = |at: u64, v1: &[u8], roots: &[u8]| -> std::io::Result<()> {
        assert_eq!(
            at as usize,
            consumed.get(),
            "the stream is past the reported piece"
        );
        let pieces = at as usize / plen;
        assert_eq!(v1, &want.v1_pieces[..pieces * 20]);
        assert_eq!(roots, &want.layer[..pieces * 32]);
        seen.push(at);
        Ok(())
    };
    let resumed = Resumed {
        from: None,
        on_piece: Some(&mut cb),
    };
    let mut got = hash_file_from(&mut r, plen as u64, pad, false, false, None, resumed).unwrap();
    assert_eq!(seen.len(), d.len() / plen);
    got.sha256 = want.sha256.clone();
    assert_eq!(got, want);
}
