//! The blocking half of a build: stream every file that is not already done and hash it with the
//! crate's hybrid hasher. One at a time with piece checkpoints, or up to N files at once with
//! file-boundary checkpoints committed in torrent order (so a checkpoint is always a prefix).

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::sync::mpsc;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use super::blocks::BlockSidecar;
use super::checkpoint::{DoneFile, Partial, save_files};
use super::errors::{WorkError, WorkResult};
use super::job::{Job, JobFile};
use super::resumable::ResumableSha256;
use super::source::{Stream, StreamCtx};
use super::state::Lane;
use crate::torrent::hybrid::merkle::{BLOCK, piece_pad};
use crate::torrent::hybrid::{FileHashed, Resume, Resumed, hash_file, hash_file_from};

/// Piece checkpoints are saved at most this often; a finished file always is.
const PIECE_SAVE_EVERY: Duration = Duration::from_secs(5);

pub struct Hashing {
    pub stream: StreamCtx,
    pub job: Job,
    pub lane: Lane,
    pub files: Vec<JobFile>,
    pub plen: u64,
    pub proofs: bool,
    pub done: Vec<DoneFile>,
    pub partial: Option<Partial>,
    pub blocks: Option<BlockSidecar>,
}

pub struct Hashed {
    /// Per file, torrent order.
    pub hashed: Vec<FileHashed>,
    /// path -> (sha256, size) as streamed (or as saved, for finished files).
    pub sums: HashMap<String, (String, u64)>,
    pub blocks: Option<BlockSidecar>,
}

fn size_of(f: &JobFile) -> u64 {
    f.size.unwrap_or(0)
}

impl Hashing {
    fn padded(&self) -> bool {
        self.files.len() > 1
    }

    fn pad(&self) -> [u8; 32] {
        piece_pad((self.plen as usize) / BLOCK)
    }

    /// Record a finished file and save the file-boundary checkpoint.
    fn commit(&mut self, path: &str, digest: &str, h: &FileHashed) -> WorkResult<()> {
        self.done.push(DoneFile {
            path: path.to_owned(),
            size: h.size,
            sha256: digest.to_owned(),
            hashed: h.clone(),
        });
        self.partial = None;
        if let Some(b) = self.blocks.as_mut() {
            b.flush().map_err(|e| WorkError::Local(e.to_string()))?;
        }
        save_files(
            &self.lane,
            &self.job,
            self.plen,
            self.proofs,
            &self.done,
            None,
        )
    }

    pub fn run(mut self, threads: usize) -> WorkResult<Hashed> {
        let mut sums: HashMap<String, (String, u64)> = self
            .done
            .iter()
            .map(|d| (d.path.clone(), (d.sha256.clone(), d.size)))
            .collect();
        let mut results: HashMap<String, FileHashed> = self
            .done
            .iter()
            .map(|d| (d.path.clone(), d.hashed.clone()))
            .collect();
        if threads > 1 {
            self.parallel(threads, &mut sums, &mut results)?;
        } else {
            self.sequential(&mut sums, &mut results)?;
        }
        let hashed = self
            .files
            .iter()
            .map(|f| results.remove(&f.path).ok_or(WorkError::Stopped))
            .collect::<WorkResult<_>>()?;
        Ok(Hashed {
            hashed,
            sums,
            blocks: self.blocks,
        })
    }

    fn sequential(
        &mut self,
        sums: &mut HashMap<String, (String, u64)>,
        results: &mut HashMap<String, FileHashed>,
    ) -> WorkResult<()> {
        let (plen, pad, padded) = (self.plen, self.pad(), self.padded());
        let mut last_save: Option<Instant> = None;
        for f in self.files.clone() {
            if results.contains_key(&f.path) {
                continue;
            }
            let resume = self.partial.clone().filter(|p| p.path == f.path);
            let (offset, sha) = match &resume {
                Some(p) => (
                    p.offset,
                    ResumableSha256::restore(&p.sha256, p.offset).map_err(WorkError::Checkpoint)?,
                ),
                None => (0, ResumableSha256::new()),
            };
            let mut stream = Stream::open(&self.stream, &f.path, offset, sha, f.size)?;
            if let Some(b) = self.blocks.as_mut() {
                b.begin(&f.path);
            }
            let sha = stream.sha();
            let (size, lane, job, done) = (size_of(&f), &self.lane, &self.job, &self.done);
            let partial = &mut self.partial;
            let mut on_piece = |at: u64, v1: &[u8], roots: &[u8]| -> std::io::Result<()> {
                if at >= size {
                    return Ok(()); // the finished-file checkpoint follows
                }
                let state = sha
                    .lock()
                    .map_err(|_| std::io::Error::other("hash state poisoned"))?
                    .checkpoint();
                let state =
                    state.map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                let p = partial.insert(Partial {
                    path: f.path.clone(),
                    offset: at,
                    v1: v1.to_vec(),
                    roots: roots.to_vec(),
                    sha256: state.to_vec(),
                });
                if last_save.is_none_or(|t| t.elapsed() >= PIECE_SAVE_EVERY) {
                    last_save = Some(Instant::now());
                    save_files(lane, job, plen, self.proofs, done, Some(p))
                        .map_err(WorkError::into_io)?;
                }
                Ok(())
            };
            let from = resume.map(|p| Resume {
                offset: p.offset,
                v1: p.v1,
                roots: p.roots,
            });
            let blocks = self.blocks.as_mut().map(|b| b as &mut dyn Write);
            let resumed = Resumed {
                from,
                on_piece: Some(&mut on_piece),
            };
            let h = hash_file_from(&mut stream, plen, pad, padded, false, blocks, resumed)
                .map_err(|e| WorkError::from_io(e, &f.path))?;
            let (digest, got) = stream
                .finished()
                .ok_or_else(|| WorkError::Failed(format!("{}: the stream did not end", f.path)))?;
            drop(stream);
            sums.insert(f.path.clone(), (digest.clone(), got));
            self.commit(&f.path, &digest, &h)?;
            results.insert(f.path.clone(), h);
        }
        Ok(())
    }

    /// Hash files concurrently, at most threads*2 ahead of the commit point, and commit each in torrent
    /// order as soon as everything before it is committed, so an interruption keeps the finished prefix.
    fn parallel(
        &mut self,
        threads: usize,
        sums: &mut HashMap<String, (String, u64)>,
        results: &mut HashMap<String, FileHashed>,
    ) -> WorkResult<()> {
        let pending: Vec<JobFile> = self
            .files
            .iter()
            .filter(|f| !results.contains_key(&f.path))
            .cloned()
            .collect();
        let window = threads * 2;
        let (plen, pad, padded, keep_blocks) =
            (self.plen, self.pad(), self.padded(), self.blocks.is_some());
        let ctx = self.stream.clone();
        // (next index to hand out, files committed, stopped)
        let gate = (Mutex::new((0usize, 0usize, false)), Condvar::new());
        type Out = WorkResult<(FileHashed, Option<std::fs::File>, (String, u64))>;
        let hash_one = |f: &JobFile| -> Out {
            let mut stream = Stream::open(&ctx, &f.path, 0, ResumableSha256::new(), f.size)?;
            let mut sink = match keep_blocks {
                true => Some(std::io::BufWriter::new(
                    tempfile::tempfile().map_err(|e| WorkError::Local(e.to_string()))?,
                )),
                false => None,
            };
            let w = sink.as_mut().map(|w| w as &mut dyn Write);
            let h = hash_file(&mut stream, plen, pad, padded, false, w)
                .map_err(|e| WorkError::from_io(e, &f.path))?;
            let fin = stream
                .finished()
                .ok_or_else(|| WorkError::Failed(format!("{}: the stream did not end", f.path)))?;
            let part = sink
                .map(|w| {
                    w.into_inner()
                        .map_err(|e| WorkError::Local(e.into_error().to_string()))
                })
                .transpose()?;
            Ok((h, part, fin))
        };
        std::thread::scope(|scope| -> WorkResult<()> {
            let (tx, rx) = mpsc::channel::<(usize, Out)>();
            for _ in 0..threads.min(pending.len()) {
                let (tx, gate, pending, hash_one) = (tx.clone(), &gate, &pending, &hash_one);
                scope.spawn(move || {
                    loop {
                        let i = {
                            let Ok(mut g) = gate.0.lock() else { return };
                            loop {
                                if g.2 || g.0 >= pending.len() {
                                    return;
                                }
                                if g.0 < g.1 + window {
                                    break;
                                }
                                g = match gate.1.wait(g) {
                                    Ok(g) => g,
                                    Err(_) => return,
                                };
                            }
                            g.0 += 1;
                            g.0 - 1
                        };
                        if tx.send((i, hash_one(&pending[i]))).is_err() {
                            return;
                        }
                    }
                });
            }
            drop(tx);
            let stop = || {
                ctx.cancel.cancel();
                if let Ok(mut g) = gate.0.lock() {
                    g.2 = true;
                }
                gate.1.notify_all();
            };
            let mut early: BTreeMap<usize, Out> = BTreeMap::new();
            for (head, f) in pending.iter().enumerate() {
                let out = loop {
                    if let Some(o) = early.remove(&head) {
                        break o;
                    }
                    match rx.recv() {
                        Ok((i, o)) => {
                            early.insert(i, o);
                        }
                        Err(_) => break Err(WorkError::Stopped),
                    }
                };
                let committed = out.and_then(|(h, part, (digest, size))| {
                    if let (Some(b), Some(part)) = (self.blocks.as_mut(), part) {
                        b.append_from(&f.path, part)
                            .map_err(|e| WorkError::Local(e.to_string()))?;
                    }
                    sums.insert(f.path.clone(), (digest.clone(), size));
                    self.commit(&f.path, &digest, &h)?;
                    results.insert(f.path.clone(), h);
                    Ok(())
                });
                if let Err(e) = committed {
                    stop();
                    return Err(e);
                }
                if let Ok(mut g) = gate.0.lock() {
                    g.1 += 1;
                }
                gate.1.notify_all();
            }
            Ok(())
        })
    }
}
