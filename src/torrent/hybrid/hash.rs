//! One file's hashes, streamed in 16 KiB blocks with no shared state, so files can be hashed in parallel.
//! With BEP 47 padding every file starts on a piece boundary, so its v1 pieces are complete on their own.

use std::io::{Read, Write};

use sha1::Sha1;
use sha2::{Digest, Sha256};

use super::merkle::{BLOCK, Hash, ZERO, merkle, merkle_width};

/// What one file contributes to the torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHashed {
    pub size: u64,
    /// v2 pieces root; None for an empty file.
    pub root: Option<Hash>,
    /// v2 piece layer; empty unless the file is longer than one piece.
    pub layer: Vec<u8>,
    /// v1 piece hashes (20 bytes each), the pad's zeros folded into the last piece.
    pub v1_pieces: Vec<u8>,
    /// Whole-file sha256, when asked for.
    pub sha256: Option<String>,
}

struct V1Pieces {
    plen: u64,
    hash: Sha1,
    filled: u64,
    done: Vec<u8>,
}

impl V1Pieces {
    fn add(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            let take = data.len().min((self.plen - self.filled) as usize);
            self.hash.update(&data[..take]);
            self.filled += take as u64;
            data = &data[take..];
            if self.filled == self.plen {
                self.done
                    .extend_from_slice(&std::mem::take(&mut self.hash).finalize());
                self.filled = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.filled > 0 {
            self.done.extend_from_slice(&self.hash.finalize());
        }
        self.done
    }
}

/// Fill `buf` from `r` unless the stream ends first; returns the bytes read.
fn read_block(r: &mut dyn Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// Hash one file. `padded`: a multi-file torrent, where a pad follows any file not ending on a piece.
pub fn hash_file(
    r: &mut dyn Read,
    plen: u64,
    piece_pad: Hash,
    padded: bool,
    keep_sum: bool,
    mut blocks: Option<&mut dyn Write>,
) -> std::io::Result<FileHashed> {
    let per_piece = (plen as usize) / BLOCK;
    let mut v1 = V1Pieces {
        plen,
        hash: Sha1::new(),
        filled: 0,
        done: Vec::new(),
    };
    let mut whole = keep_sum.then(Sha256::new);
    let (mut size, mut leaves, mut piece_roots) = (0u64, Vec::new(), Vec::<Hash>::new());
    let mut buf = vec![0u8; BLOCK];
    loop {
        let n = read_block(r, &mut buf)?;
        if n == 0 {
            break;
        }
        let block = &buf[..n];
        size += n as u64;
        v1.add(block);
        if let Some(w) = whole.as_mut() {
            w.update(block);
        }
        let leaf: Hash = Sha256::digest(block).into();
        if let Some(w) = blocks.as_mut() {
            w.write_all(&leaf)?;
        }
        leaves.push(leaf);
        if leaves.len() == per_piece {
            piece_roots.push(merkle(&leaves, ZERO));
            leaves.clear();
        }
        if n < BLOCK {
            break;
        }
    }
    if padded && size > 0 {
        let mut pad = (plen - size % plen) % plen;
        let zeros = [0u8; BLOCK];
        while pad > 0 {
            let take = pad.min(BLOCK as u64) as usize;
            v1.add(&zeros[..take]);
            pad -= take as u64;
        }
    }
    let (root, layer) = if size > plen {
        if !leaves.is_empty() {
            piece_roots.push(merkle_width(&leaves, ZERO, per_piece));
        }
        (Some(merkle(&piece_roots, piece_pad)), piece_roots.concat())
    } else if size > 0 {
        (
            Some(
                piece_roots
                    .first()
                    .copied()
                    .unwrap_or_else(|| merkle(&leaves, ZERO)),
            ),
            Vec::new(),
        )
    } else {
        (None, Vec::new())
    };
    Ok(FileHashed {
        size,
        root,
        layer,
        v1_pieces: v1.finish(),
        sha256: whole.map(|w| hex::encode(w.finalize())),
    })
}
