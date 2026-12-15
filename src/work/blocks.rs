//! Every 16 KiB block hash of one job, in torrent order, in a file kept with the lane's checkpoint
//! (`work-files[-NAME].blocks`, 0600). pf work streams the files and cannot read them again, so the
//! block proofs after the build are answered from here; a resumed job keeps what the last run wrote.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::torrent::hybrid::Blocks;
use crate::torrent::hybrid::merkle::{BLOCK, Hash, ZERO, merkle_width};

pub struct BlockSidecar {
    file: File,
    /// Written hashes not yet in the file (flushed at piece and file boundaries).
    pending: Vec<u8>,
    /// (path, index of its first hash, hash count) in the order written.
    files: Vec<(String, u64, u64)>,
    current: Option<usize>,
    /// Bytes written for the current file, so a count is whole hashes only.
    current_bytes: u64,
    count: u64,
}

impl BlockSidecar {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let mut opts = std::fs::OpenOptions::new();
        // Not `append`: Windows refuses to truncate (`keep`) an append-only handle.
        opts.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        Ok(BlockSidecar {
            file: opts.open(path)?,
            pending: Vec::new(),
            files: Vec::new(),
            current: None,
            current_bytes: 0,
            count: 0,
        })
    }

    /// Start (or continue) a file's hashes.
    pub fn begin(&mut self, path: &str) {
        let at = match self.files.iter().position(|(p, _, _)| p == path) {
            Some(i) => i,
            None => {
                self.files.push((path.to_owned(), self.count, 0));
                self.files.len() - 1
            }
        };
        self.current = Some(at);
        self.current_bytes = self.files[at].2 * 32;
    }

    /// Start after the hashes an earlier run left for `kept` ([(path, hash count)] in the order written)
    /// and drop anything after them.
    pub fn keep(&mut self, kept: &[(String, u64)]) -> std::io::Result<()> {
        self.flush()?;
        let total = kept
            .iter()
            .try_fold(0u64, |acc, (_, n)| acc.checked_add(*n))
            .and_then(|n| n.checked_mul(32))
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "block count overflow")
            })?;
        self.file.set_len(total)?;
        for (path, n) in kept {
            self.files.push((path.clone(), self.count, *n));
            self.count += n;
        }
        Ok(())
    }

    /// Append one file's hashes from a finished parallel worker's temporary file.
    pub fn append_from(&mut self, path: &str, mut part: File) -> std::io::Result<()> {
        self.begin(path);
        part.seek(SeekFrom::Start(0))?;
        std::io::copy(&mut part, self)?;
        self.flush()
    }

    fn read_hashes(&mut self, first: u64, count: u64) -> std::io::Result<Vec<Hash>> {
        self.flush()?;
        let mut data = vec![0u8; (count * 32) as usize];
        self.file.seek(SeekFrom::Start(first * 32))?;
        self.file.read_exact(&mut data)?;
        Ok(data.as_chunks::<32>().0.to_vec())
    }

    /// Check a partial file's saved block hashes against its saved piece roots.
    pub fn verify_partial(&mut self, path: &str, roots: &[u8], plen: u64) -> Result<(), String> {
        let per_piece = plen / BLOCK as u64;
        let (first, count) = self
            .files
            .iter()
            .find(|(p, _, _)| p == path)
            .map(|(_, f, c)| (*f, *c))
            .unwrap_or((0, 0));
        if count % per_piece != 0 || roots.len() as u64 != count / per_piece * 32 {
            return Err(format!("invalid saved block hashes for {path}"));
        }
        for piece in 0..count / per_piece {
            let corrupt = || format!("saved block hashes are corrupt for {path}");
            let layer = self
                .read_hashes(first + piece * per_piece, per_piece)
                .map_err(|_| corrupt())?;
            let root = merkle_width(&layer, ZERO, per_piece as usize);
            let at = (piece * 32) as usize;
            if root[..] != roots[at..at + 32] {
                return Err(corrupt());
            }
        }
        Ok(())
    }

    /// The hashes as the proof code reads them: a handle on this file and its table.
    pub fn to_blocks(&mut self) -> std::io::Result<Blocks> {
        self.flush()?;
        Ok(Blocks {
            file: self.file.try_clone()?,
            files: self.files.clone(),
        })
    }
}

impl Write for BlockSidecar {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.pending.extend_from_slice(buf);
        self.current_bytes += buf.len() as u64;
        if let Some(i) = self.current {
            let before = self.files[i].2;
            self.files[i].2 = self.current_bytes / 32;
            self.count += self.files[i].2 - before;
        }
        if self.pending.len() >= 1 << 20 {
            self.flush()?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.pending.is_empty() {
            // Reads move the cursor, so go back to the end.
            self.file.seek(SeekFrom::End(0))?;
            self.file.write_all(&self.pending)?;
            self.pending.clear();
        }
        self.file.flush()
    }
}

impl Drop for BlockSidecar {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::torrent::hybrid::merkle::merkle;

    #[test]
    fn kept_hashes_survive_and_partials_verify() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("b.blocks");
        let leaves: Vec<Hash> = (0..32u8).map(|i| [i; 32]).collect();
        {
            let mut s = BlockSidecar::open(&path).expect("open");
            s.begin("a");
            s.write_all(&[9; 64]).expect("write");
            s.begin("big");
            for l in &leaves {
                s.write_all(l).expect("write");
            }
            s.write_all(&[7; 32]).expect("write"); // past the checkpoint: dropped on keep
        }
        let mut s = BlockSidecar::open(&path).expect("reopen");
        s.keep(&[("a".into(), 2), ("big".into(), 32)])
            .expect("keep");
        assert_eq!(std::fs::metadata(&path).expect("meta").len(), 34 * 32);
        let plen = 16 * BLOCK as u64;
        let roots = [merkle(&leaves[..16], ZERO), merkle(&leaves[16..], ZERO)].concat();
        s.verify_partial("big", &roots, plen).expect("verifies");
        let mut wrong = roots.clone();
        wrong[0] ^= 1;
        assert!(s.verify_partial("big", &wrong, plen).is_err());
        s.begin("big");
        s.write_all(&[1; 32]).expect("write");
        let b = s.to_blocks().expect("blocks");
        assert_eq!(b.files, vec![("a".into(), 0, 2), ("big".into(), 2, 33)]);
        // The write after a read landed at the end, not at the read position.
        let saved = std::fs::read(&path).expect("read");
        assert_eq!(saved.len(), 35 * 32);
        assert_eq!(saved[34 * 32..], [1; 32]);
    }
}
