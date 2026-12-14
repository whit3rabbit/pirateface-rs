//! Path walking and hashing for `pf origin`: the files under each path, sorted, hashed.
//!
//! Tiny files found by recursion are noise unless `all`; files named on the command line are always
//! included. Unusable paths and unreadable files are reported through `note` and counted, never raised.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::pyfmt::{self, python_path};

use crate::config::MIN_FILE_BYTES;
use crate::error::Error;
use crate::util::hash::sha256_file;

/// One hashed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hashed {
    pub path: PathBuf,
    pub sha256: String,
    pub size: u64,
}

/// What `collect` found: the hashed files sorted by path, and how many paths or files failed.
#[derive(Debug, Default)]
pub struct Collected {
    pub hashed: Vec<Hashed>,
    pub errors: usize,
}

impl Collected {
    /// The distinct digests, sorted (the order they are looked up in).
    pub fn digests(&self) -> Vec<String> {
        let mut d: Vec<String> = self.hashed.iter().map(|h| h.sha256.clone()).collect();
        d.sort();
        d.dedup();
        d
    }
}

/// Every file under `dir`, recursively. Symlinked folders are not followed (Python's `rglob` default)
/// and unreadable folders are skipped silently, as `rglob` does.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            walk(&path, out);
        } else if path.is_file() {
            // Python's Path(".") / "x" is "x", not "./x".
            out.push(python_path(&path));
        }
    }
}

/// Files named by `paths` and the explicit ones; unusable paths are reported and counted.
fn expand(
    paths: &[PathBuf],
    note: &mut dyn FnMut(String),
) -> (Vec<PathBuf>, HashSet<PathBuf>, usize) {
    let (mut files, mut explicit, mut errors) = (Vec::new(), HashSet::new(), 0);
    for raw in paths {
        let path = python_path(raw);
        if path.is_file() {
            files.push(path.clone());
            explicit.insert(path);
        } else if path.is_dir() {
            walk(&path, &mut files);
        } else {
            note(format!(
                "error: {} is not a file or directory",
                path.display()
            ));
            errors += 1;
        }
    }
    (files, explicit, errors)
}

/// `files` without the tiny ones found by recursion. Explicit files, and files whose size cannot be
/// read, are kept.
fn drop_small(
    files: Vec<PathBuf>,
    explicit: &HashSet<PathBuf>,
    note: &mut dyn FnMut(String),
) -> Vec<PathBuf> {
    let mut skipped = 0usize;
    let kept: Vec<PathBuf> = files
        .into_iter()
        .filter(|p| {
            if explicit.contains(p) {
                return true;
            }
            match fs::metadata(p) {
                Ok(m) if m.len() < MIN_FILE_BYTES => {
                    skipped += 1;
                    false
                }
                _ => true,
            }
        })
        .collect();
    if skipped > 0 {
        note(format!(
            "skipped {skipped} file(s) under {} MiB (--all to include)",
            MIN_FILE_BYTES >> 20
        ));
    }
    kept
}

/// Hash every file under `paths` (sorted by path). `all` keeps files under 1 MiB found by recursion.
pub fn collect(paths: &[PathBuf], all: bool, note: &mut dyn FnMut(String)) -> Collected {
    let (files, explicit, mut errors) = expand(paths, note);
    let mut files: Vec<PathBuf> = files
        .into_iter()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    // Python sorts by str(path): byte order, not Path's component order ("a-b" before "a/b").
    files.sort_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
    if !all {
        files = drop_small(files, &explicit, note);
    }
    let mut hashed = Vec::new();
    for path in files {
        let result = sha256_file(&path).and_then(|d| {
            let size = fs::metadata(&path).map_err(|e| Error::io(&path, e))?.len();
            Ok((d, size))
        });
        match result {
            Ok((sha256, size)) => hashed.push(Hashed { path, sha256, size }),
            Err(e) => {
                note(format!(
                    "error: {} could not be read ({})",
                    path.display(),
                    pyfmt::error(&e)
                ));
                errors += 1;
            }
        }
    }
    Collected { hashed, errors }
}
