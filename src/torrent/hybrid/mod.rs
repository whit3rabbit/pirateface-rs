//! Hybrid (BitTorrent v1 + v2, BEP 52) torrents laid out as libtorrent's create_torrent does, byte for
//! byte with the Python client (docs/PACKING_SPEC.md upstream):
//! - files sorted bytewise per path component; with more than one file, a BEP 47 pad after every file
//!   that does not end on a piece boundary (the last included), named `.pad/<n>-<length>`;
//! - v2: a merkle tree of 16 KiB blocks per file; a file longer than one piece is padded to whole pieces
//!   and its piece layer stored in "piece layers"; empty files have no root.

mod hash;
pub mod merkle;
mod walk;

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use sha1::Sha1;
use sha2::{Digest, Sha256};

pub use hash::FileHashed;
pub use walk::files_under;

use crate::bencode::{Value, encode};
use crate::error::{Error, Result};
use crate::util::paths::listing_problems;

const MIN_EXP: u32 = 18;
const MAX_EXP: u32 = 26;
const TARGET_PIECES: f64 = 2000.0;
/// 57k pieces x (20 B v1 + 32 B v2) is about 3 MB, the site's .torrent upload limit.
pub const MAX_PIECES: f64 = 57_000.0;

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
    /// Set to stop hashing early (the build then fails with `Error::Cancelled`).
    pub stop: Option<&'a AtomicBool>,
}

pub struct Built {
    pub torrent: Vec<u8>,
    pub info: Vec<u8>,
    pub v1: String,
    pub v2: String,
    /// sha256 per path, when `keep_sums` was set (files from `done` keep theirs).
    pub sums: BTreeMap<String, String>,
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
            std::fs::metadata(&f)
                .map(|m| sum + m.len())
                .map_err(|e| Error::io(&f, e))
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
    if !plen.is_power_of_two() || plen < merkle::BLOCK as u64 {
        return Err(Error::Invalid(format!(
            "piece length {plen} is not a power of two >= 16 KiB"
        )));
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
                };
                hash::hash_file(&mut r, plen, pad, padded, opts.keep_sums)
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
    Ok(assemble(name, &sources, &hashed, trackers, plen))
}

#[derive(Debug)]
struct StopRequested;

impl std::fmt::Display for StopRequested {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stopped")
    }
}

impl std::error::Error for StopRequested {}

/// A reader that fails once `stop` is set (checked per read), so hashing ends within one block.
struct Stoppable<'a> {
    inner: &'a mut (dyn Read + Send),
    stop: Option<&'a AtomicBool>,
}

impl Read for Stoppable<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
            return Err(std::io::Error::other(StopRequested));
        }
        self.inner.read(buf)
    }
}

fn assemble(
    name: &str,
    sources: &[Source],
    hashed: &[FileHashed],
    trackers: &[String],
    plen: u64,
) -> Built {
    let padded = sources.len() > 1;
    let (mut files, mut tree, mut layers, mut pieces, mut sums) = (
        Vec::new(),
        BTreeMap::new(),
        BTreeMap::new(),
        Vec::new(),
        BTreeMap::new(),
    );
    let mut pad_index = 0;
    for (s, h) in sources.iter().zip(hashed) {
        pieces.extend_from_slice(&h.v1_pieces);
        if let Some(sum) = &h.sha256 {
            sums.insert(s.path.join("/"), sum.clone());
        }
        let mut entry = BTreeMap::from([(b"length".to_vec(), Value::Int(h.size as i64))]);
        if let Some(root) = h.root {
            entry.insert(b"pieces root".to_vec(), Value::bytes(root.to_vec()));
            if !h.layer.is_empty() {
                layers.insert(root.to_vec(), Value::bytes(h.layer.clone()));
            }
        }
        insert_tree(&mut tree, &s.path, Value::Dict(entry));
        let path = Value::List(s.path.iter().map(|c| Value::str(c)).collect());
        files.push(Value::dict([
            ("length", Value::Int(h.size as i64)),
            ("path", path),
        ]));
        let pad = (plen - h.size % plen) % plen;
        if pad > 0 && padded {
            pad_index += 1;
            let p = Value::List(vec![
                Value::str(".pad"),
                Value::str(&format!("{pad_index}-{pad}")),
            ]);
            files.push(Value::dict([
                ("attr", Value::str("p")),
                ("length", Value::Int(pad as i64)),
                ("path", p),
            ]));
        }
    }
    let info = Value::dict([
        ("file tree", Value::Dict(tree)),
        ("files", Value::List(files)),
        ("meta version", Value::Int(2)),
        ("name", Value::str(name)),
        ("piece length", Value::Int(plen as i64)),
        ("pieces", Value::Bytes(pieces)),
    ]);
    let info_bytes = encode(&info);
    let announce_list = Value::List(
        trackers
            .iter()
            .map(|t| Value::List(vec![Value::str(t)]))
            .collect(),
    );
    let torrent = encode(&Value::dict([
        ("announce", Value::str(&trackers[0])),
        ("announce-list", announce_list),
        ("info", info),
        ("piece layers", Value::Dict(layers)),
    ]));
    Built {
        v1: hex::encode(Sha1::digest(&info_bytes)),
        v2: hex::encode(Sha256::digest(&info_bytes)),
        info: info_bytes,
        torrent,
        sums,
    }
}

fn insert_tree(tree: &mut BTreeMap<Vec<u8>, Value>, path: &[String], entry: Value) {
    let mut node = tree;
    for part in path {
        let child = node
            .entry(part.as_bytes().to_vec())
            .or_insert_with(|| Value::Dict(BTreeMap::new()));
        let Value::Dict(d) = child else {
            unreachable!("tree nodes are dicts")
        };
        node = d;
    }
    node.insert(Vec::new(), entry);
}
