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

/// Bytes read and hashed per step: a whole number of blocks.
const BATCH: usize = 256 * BLOCK;
/// Below this, threads cost more than they save.
const PARALLEL_MIN: usize = 16 * BLOCK;

/// Hash one batch: feed v1 and the whole-file digest, return its leaf hashes. With `read`, also fill
/// the next batch from the stream and return its length (0 without one).
fn hash_batch<R: Read + ?Sized>(
    data: &[u8],
    v1: &mut V1Pieces,
    whole: Option<&mut Sha256>,
    read: Option<(&mut R, &mut Vec<u8>)>,
) -> std::io::Result<(Vec<Hash>, usize)> {
    let leaves_of =
        |d: &[u8]| -> Vec<Hash> { d.chunks(BLOCK).map(|b| Sha256::digest(b).into()).collect() };
    if data.len() < PARALLEL_MIN {
        v1.add(data);
        if let Some(w) = whole {
            w.update(data);
        }
        let leaves = leaves_of(data);
        let next = match read {
            Some((r, buf)) => read_block(r, buf)?,
            None => 0,
        };
        return Ok((leaves, next));
    }
    let lost = || std::io::Error::other("a hashing thread panicked");
    std::thread::scope(|s| {
        let v1_lane = s.spawn(|| v1.add(data));
        let whole_lane = whole.map(|w| s.spawn(move || w.update(data)));
        let leaf_lane = s.spawn(|| leaves_of(data));
        // Read on this thread while the lanes hash; join them before reporting a read error.
        let next = match read {
            Some((r, buf)) => read_block(r, buf),
            None => Ok(0),
        };
        v1_lane.join().map_err(|_| lost())?;
        if let Some(lane) = whole_lane {
            lane.join().map_err(|_| lost())?;
        }
        let leaves = leaf_lane.join().map_err(|_| lost())?;
        Ok((leaves, next?))
    })
}

/// Fill `buf` from `r` unless the stream ends first; returns the bytes read.
fn read_block<R: Read + ?Sized>(r: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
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

/// An interrupted file's state at a piece boundary: bytes hashed so far (a whole number of pieces), its
/// v1 piece hashes and its v2 piece roots. pf work resumes a network stream there instead of from byte 0.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resume {
    pub offset: u64,
    pub v1: Vec<u8>,
    pub roots: Vec<u8>,
}

/// Called at each piece boundary with (bytes so far, this file's v1 piece hashes, its v2 piece roots).
pub type OnPiece<'a> = &'a mut dyn FnMut(u64, &[u8], &[u8]) -> std::io::Result<()>;

/// Where a resumable hash starts and who hears about each finished piece.
#[derive(Default)]
pub struct Resumed<'a> {
    pub from: Option<Resume>,
    pub on_piece: Option<OnPiece<'a>>,
}

/// Hash one file. `padded`: a multi-file torrent, where a pad follows any file not ending on a piece.
pub fn hash_file(
    r: &mut dyn Read,
    plen: u64,
    piece_pad: Hash,
    padded: bool,
    keep_sum: bool,
    blocks: Option<&mut dyn Write>,
) -> std::io::Result<FileHashed> {
    hash_file_from(
        r,
        plen,
        piece_pad,
        padded,
        keep_sum,
        blocks,
        Resumed::default(),
    )
}

/// `hash_file`, resumed from a saved piece boundary (`r` then yields the bytes after it). A whole-file
/// sha256 cannot resume, so `keep_sum` is refused with one; the caller keeps its own resumable hash.
/// The block writer is flushed before each `on_piece`, so a checkpoint never counts hashes still buffered.
pub fn hash_file_from(
    r: &mut dyn Read,
    plen: u64,
    piece_pad: Hash,
    padded: bool,
    keep_sum: bool,
    mut blocks: Option<&mut dyn Write>,
    resumed: Resumed<'_>,
) -> std::io::Result<FileHashed> {
    if !plen.is_power_of_two() || !(BLOCK as u64..=super::MAX_PIECE_LENGTH).contains(&plen) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid piece length {plen}"),
        ));
    }
    let per_piece = (plen as usize) / BLOCK;
    let mut v1 = V1Pieces {
        plen,
        hash: Sha1::new(),
        filled: 0,
        done: Vec::new(),
    };
    let mut whole = keep_sum.then(Sha256::new);
    let (mut size, mut leaves, mut piece_roots) = (0u64, Vec::new(), Vec::<Hash>::new());
    let Resumed { from, mut on_piece } = resumed;
    if let Some(from) = from {
        let pieces = from.offset / plen;
        let ok = !keep_sum
            && from.offset.is_multiple_of(plen)
            && pieces.checked_mul(20) == Some(from.v1.len() as u64)
            && pieces.checked_mul(32) == Some(from.roots.len() as u64);
        if !ok {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the saved piece state does not fit this file",
            ));
        }
        size = from.offset;
        v1.done = from.v1;
        // The length check above leaves no remainder.
        piece_roots = from.roots.as_chunks::<32>().0.to_vec();
    }
    // Read in batches. A large batch's digests (v1 SHA-1, the v2 leaves, the whole-file sha256) run
    // on their own threads, and the next batch is read meanwhile; a short one stays on this thread, so
    // small files cost no thread spawns. Leaves are consumed in order here, so the block writer and
    // `on_piece` see exactly what a block-at-a-time pass would.
    // With `on_piece` the caller checkpoints the stream's own state at each piece boundary, so the
    // stream must not be past it then: batches end on piece boundaries and nothing is read ahead.
    let ahead = on_piece.is_none();
    let batch = if ahead {
        BATCH
    } else {
        BATCH.min(plen as usize)
    };
    let mut cur = vec![0u8; batch];
    let mut next = if ahead { vec![0u8; batch] } else { Vec::new() };
    let mut n = read_block(r, &mut cur)?;
    while n > 0 {
        let more = n == batch;
        let read = (more && ahead).then_some((&mut *r, &mut next));
        let (batch_leaves, next_n) = hash_batch(&cur[..n], &mut v1, whole.as_mut(), read)?;
        for (i, leaf) in batch_leaves.into_iter().enumerate() {
            size += (n - i * BLOCK).min(BLOCK) as u64;
            if let Some(w) = blocks.as_mut() {
                w.write_all(&leaf)?;
            }
            leaves.push(leaf);
            if leaves.len() == per_piece {
                piece_roots.push(merkle(&leaves, ZERO));
                leaves.clear();
                if let Some(cb) = on_piece.as_mut() {
                    if let Some(w) = blocks.as_mut() {
                        w.flush()?;
                    }
                    cb(size, &v1.done, &piece_roots.concat())?;
                }
            }
        }
        if !more {
            break;
        }
        if ahead {
            std::mem::swap(&mut cur, &mut next);
            n = next_n;
        } else {
            n = read_block(r, &mut cur)?;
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

#[cfg(test)]
#[path = "hash_tests.rs"]
mod tests;
