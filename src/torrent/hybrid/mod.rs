//! Hybrid (BitTorrent v1 + v2, BEP 52) torrents laid out as libtorrent's create_torrent does, byte for
//! byte with the Python client (docs/PACKING_SPEC.md upstream):
//! - files sorted bytewise per path component; with more than one file, a BEP 47 pad after every file
//!   that does not end on a piece boundary (the last included), named `.pad/<n>-<length>`;
//! - v2: a merkle tree of 16 KiB blocks per file; a file longer than one piece is padded to whole pieces
//!   and its piece layer stored in "piece layers"; empty files have no root.

mod hash;
mod layout;
pub mod merkle;
mod walk;

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub use hash::{FileHashed, OnPiece, Resume, Resumed, hash_file, hash_file_from};
pub use walk::files_under;

use crate::error::{Error, Result};
use crate::util::paths::{listing_problems, unsafe_here};
use crate::util::text::printable;

const MIN_EXP: u32 = 18;
const MAX_EXP: u32 = 26;
const TARGET_PIECES: f64 = 2000.0;
/// 57k pieces x (20 B v1 + 32 B v2) is about 3 MB, the site's .torrent upload limit.
pub const MAX_PIECES: f64 = 57_000.0;
/// Largest piece length this builder supports (256 MiB).
pub const MAX_PIECE_LENGTH: u64 = 256 << 20;

/// About 2000 pieces, 256 KiB to 64 MiB; up to 256 MiB for very large repos.
pub fn piece_length(total: u64) -> u64 {
    let pieces = |exp: u32| total as f64 / (1u64 << exp) as f64;
    let mut exp = MIN_EXP;
    while exp < MAX_EXP && pieces(exp) > TARGET_PIECES {
        exp += 1;
    }
    while pieces(exp) > MAX_PIECES && exp < MAX_EXP + 2 {
        exp += 1;
    }
    1 << exp
}

pub type Opener = Box<dyn Fn() -> std::io::Result<Box<dyn Read + Send>> + Send + Sync>;

/// One file to pack: its path components and a way to open its bytes (a file, or a network stream).
pub struct Source {
    pub path: Vec<String>,
    pub open: Opener,
}

/// Checkpoint callback: a file's path and its finished hashes.
pub type OnFile<'a> = &'a (dyn Fn(&str, &FileHashed) + Sync);

/// Progress callback: the byte count of one read, from whichever thread is hashing.
pub type OnBytes<'a> = &'a (dyn Fn(u64) + Sync);

#[derive(Default)]
pub struct Options<'a> {
    /// Hash at most this many files at once (0 or 1: one at a time). The output is identical either way.
    pub threads: usize,
    /// Also compute each file's sha256 in the same pass.
    pub keep_sums: bool,
    /// Files hashed by an earlier run, used instead of opening them.
    pub done: HashMap<String, FileHashed>,
    /// Called once per newly hashed file (completion order), so a run can be resumed.
    pub on_file: Option<OnFile<'a>>,
    /// Called as bytes are read for hashing (not for files taken from `done`), so a caller can show
    /// progress. Runs on the hashing threads: keep it cheap.
    pub on_bytes: Option<OnBytes<'a>>,
    /// Set to stop hashing early (the build then fails with `Error::Cancelled`).
    pub stop: Option<&'a AtomicBool>,
    /// Keep every 16 KiB block hash (on disk), for the site's block proofs.
    pub keep_blocks: bool,
}

/// Every block hash of one build in torrent order, 32 bytes each, in a temporary file.
pub struct Blocks {
    pub file: std::fs::File,
    /// (path, index of its first block hash, block count), torrent order.
    pub files: Vec<(String, u64, u64)>,
}

pub struct Built {
    pub torrent: Vec<u8>,
    pub info: Vec<u8>,
    pub v1: String,
    pub v2: String,
    /// sha256 per path, when `keep_sums` was set (files from `done` keep theirs).
    pub sums: BTreeMap<String, String>,
    /// When `keep_blocks` was set.
    pub blocks: Option<Blocks>,
}

/// The hybrid torrent of the files under `root` (its folder name is the torrent's name). `paths`: the
/// staged list to pack (preferred over a fresh walk, which may see files the stage step refused).
pub fn build(
    root: &Path,
    paths: Option<Vec<String>>,
    trackers: &[String],
    plen: Option<u64>,
    opts: Options<'_>,
) -> Result<Built> {
    let paths: Vec<Vec<String>> = match paths {
        Some(p) => p
            .iter()
            .map(|s| s.split('/').map(str::to_owned).collect())
            .collect(),
        None => files_under(root)?,
    };
    let full = |p: &[String]| p.iter().fold(root.to_path_buf(), |acc, c| acc.join(c));
    let plen = match plen {
        Some(p) => p,
        None => piece_length(paths.iter().try_fold(0u64, |sum, p| {
            let f = full(p);
            let m = std::fs::metadata(&f).map_err(|e| Error::io(&f, e))?;
            sum.checked_add(m.len())
                .ok_or_else(|| Error::Unsafe("file sizes overflow 64 bits".into()))
        })?),
    };
    let name = std::fs::canonicalize(root)
        .map_err(|e| Error::io(root, e))?
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| Error::Invalid(format!("{}: the folder name is not UTF-8", root.display())))?
        .to_owned();
    let sources = paths
        .into_iter()
        .map(|p| {
            let f = full(&p);
            let open: Opener =
                Box::new(move || Ok(Box::new(std::fs::File::open(&f)?) as Box<dyn Read + Send>));
            Source { path: p, open }
        })
        .collect();
    build_from(&name, sources, trackers, plen, opts)
}

/// The hybrid torrent of `sources`, sorted into torrent order here.
pub fn build_from(
    name: &str,
    mut sources: Vec<Source>,
    trackers: &[String],
    plen: u64,
    opts: Options<'_>,
) -> Result<Built> {
    if sources.is_empty() {
        return Err(Error::Invalid("no files to put in the torrent".into()));
    }
    if trackers.is_empty() {
        return Err(Error::Invalid(
            "a torrent needs at least one tracker".into(),
        ));
    }
    if !plen.is_power_of_two() || plen < merkle::BLOCK as u64 || plen > MAX_PIECE_LENGTH {
        return Err(Error::Invalid(format!(
            "piece length {plen} is not a power of two between 16 KiB and 256 MiB"
        )));
    }
    if name.contains('/') {
        return Err(Error::Unsafe(format!(
            "refusing {}: leaves its folder",
            printable(name)
        )));
    }
    if let Some(why) = unsafe_here(name) {
        return Err(Error::Unsafe(format!("refusing to pack {why}")));
    }
    let joined: Vec<String> = sources.iter().map(|s| s.path.join("/")).collect();
    if let Some(why) = listing_problems(joined.iter().map(String::as_str))
        .into_iter()
        .next()
    {
        return Err(Error::Unsafe(format!("refusing to pack {why}")));
    }
    sources.sort_by(|a, b| a.path.cmp(&b.path));
    let padded = sources.len() > 1;
    let pad = merkle::piece_pad((plen as usize) / merkle::BLOCK);
    let results: Vec<Mutex<Option<FileHashed>>> =
        sources.iter().map(|_| Mutex::new(None)).collect();
    let block_files: Vec<Mutex<Option<std::fs::File>>> =
        sources.iter().map(|_| Mutex::new(None)).collect();
    let failure: Mutex<Option<Error>> = Mutex::new(None);
    let next = AtomicUsize::new(0);
    let quit = AtomicBool::new(false);
    let worker = || loop {
        let i = next.fetch_add(1, Ordering::Relaxed);
        if i >= sources.len() || quit.load(Ordering::Relaxed) {
            break;
        }
        let s = &sources[i];
        let path = s.path.join("/");
        if let Some(d) = opts.done.get(&path) {
            *results[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(d.clone());
            continue;
        }
        let hashed = (s.open)()
            .and_then(|mut r| {
                let mut r = Stoppable {
                    inner: &mut *r,
                    stop: opts.stop,
                    on_bytes: opts.on_bytes,
                };
                let mut sink = match opts.keep_blocks {
                    true => Some(std::io::BufWriter::new(tempfile::tempfile()?)),
                    false => None,
                };
                let w = sink.as_mut().map(|w| w as &mut dyn std::io::Write);
                let h = hash::hash_file(&mut r, plen, pad, padded, opts.keep_sums, w)?;
                if let Some(w) = sink {
                    let f = w.into_inner().map_err(|e| e.into_error())?;
                    *block_files[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
                }
                Ok(h)
            })
            .map_err(|e| {
                if e.get_ref().is_some_and(|r| r.is::<StopRequested>()) {
                    Error::Cancelled
                } else {
                    Error::io(&path, e)
                }
            });
        match hashed {
            Ok(h) => {
                if let Some(cb) = opts.on_file {
                    cb(&path, &h);
                }
                *results[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(h);
            }
            Err(e) => {
                quit.store(true, Ordering::Relaxed);
                failure
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_or_insert(e);
            }
        }
    };
    let threads = opts.threads.clamp(1, sources.len());
    std::thread::scope(|scope| {
        for _ in 1..threads {
            scope.spawn(worker);
        }
        worker();
    });
    if let Some(e) = failure.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return Err(e);
    }
    let hashed: Vec<FileHashed> = results
        .into_iter()
        .map(|m| {
            m.into_inner()
                .unwrap_or_else(|e| e.into_inner())
                .ok_or(Error::Cancelled)
        })
        .collect::<Result<_>>()?;
    if hashed.iter().any(|h| h.size > i64::MAX as u64) {
        return Err(Error::Unsafe("a file exceeds 63-bit bencode length".into()));
    }
    let mut built = layout::assemble(name, &sources, &hashed, trackers, plen);
    if opts.keep_blocks {
        built.blocks = Some(join_blocks(&sources, block_files)?);
    }
    Ok(built)
}

/// The torrent from files already hashed (with `hash_file` / `hash_file_from`), `paths` in torrent
/// order. The same checks and layout as `build_from`: pf work streams and hashes the files itself, so
/// it can resume a file mid-way, then assembles here.
pub fn assemble(
    name: &str,
    paths: &[Vec<String>],
    hashed: &[FileHashed],
    trackers: &[String],
    plen: u64,
) -> Result<Built> {
    if paths.is_empty() || paths.len() != hashed.len() {
        return Err(Error::Invalid("no files to put in the torrent".into()));
    }
    if trackers.is_empty() {
        return Err(Error::Invalid(
            "a torrent needs at least one tracker".into(),
        ));
    }
    if !plen.is_power_of_two() || plen < merkle::BLOCK as u64 || plen > MAX_PIECE_LENGTH {
        return Err(Error::Invalid(format!(
            "piece length {plen} is not a power of two between 16 KiB and 256 MiB"
        )));
    }
    if name.contains('/') {
        return Err(Error::Unsafe(format!(
            "refusing {}: leaves its folder",
            printable(name)
        )));
    }
    if let Some(why) = unsafe_here(name) {
        return Err(Error::Unsafe(format!("refusing to pack {why}")));
    }
    if hashed.iter().any(|h| h.size > i64::MAX as u64) {
        return Err(Error::Unsafe("a file exceeds 63-bit bencode length".into()));
    }
    if !paths.windows(2).all(|w| w[0] < w[1]) {
        return Err(Error::Invalid("files are not in torrent order".into()));
    }
    let joined: Vec<String> = paths.iter().map(|p| p.join("/")).collect();
    if let Some(why) = listing_problems(joined.iter().map(String::as_str))
        .into_iter()
        .next()
    {
        return Err(Error::Unsafe(format!("refusing to pack {why}")));
    }
    Ok(layout::assemble_paths(name, paths, hashed, trackers, plen))
}

/// One file of block hashes in torrent order, from the per-file files the workers wrote.
fn join_blocks(sources: &[Source], parts: Vec<Mutex<Option<std::fs::File>>>) -> Result<Blocks> {
    use std::io::{Seek, SeekFrom};
    let mut out = tempfile::tempfile()?;
    let (mut files, mut first) = (Vec::new(), 0u64);
    for (s, part) in sources.iter().zip(parts) {
        let mut count = 0;
        if let Some(mut f) = part.into_inner().unwrap_or_else(|e| e.into_inner()) {
            f.seek(SeekFrom::Start(0))?;
            count = std::io::copy(&mut f, &mut out)? / 32;
        }
        files.push((s.path.join("/"), first, count));
        first += count;
    }
    Ok(Blocks { file: out, files })
}

#[derive(Debug)]
struct StopRequested;

impl std::fmt::Display for StopRequested {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stopped")
    }
}

impl std::error::Error for StopRequested {}

/// A reader that fails once `stop` is set (checked per read), so hashing ends within one block. It also
/// reports each read to `on_bytes`.
struct Stoppable<'a> {
    inner: &'a mut (dyn Read + Send),
    stop: Option<&'a AtomicBool>,
    on_bytes: Option<OnBytes<'a>>,
}

impl Read for Stoppable<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
            return Err(std::io::Error::other(StopRequested));
        }
        let n = self.inner.read(buf)?;
        if let (Some(cb), true) = (self.on_bytes, n > 0) {
            cb(n as u64);
        }
        Ok(n)
    }
}
