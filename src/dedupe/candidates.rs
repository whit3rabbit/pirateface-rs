//! Collect cache blob entries, and pick the ones worth hashing.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::origin::os_error;
use crate::util::patterns::DIGEST;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Shared,
    PerRepo,
}

/// One real blob: a regular file in the shared store or in a repo's own `blobs/`.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub path: PathBuf,
    pub size: u64,
    pub dev: u64,
    pub ino: u64,
    pub kind: Kind,
    pub repo: Option<String>,
    pub nlink: u64,
    /// Modification time (seconds, nanoseconds) when listed, before the blob is hashed.
    pub mtime: (i64, i64),
}

/// What a blob was when the scan listed it. `apply` replaces a blob, or links onto a target, only
/// while this still holds, so nothing changed after it was hashed is ever swapped out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Stamp {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime: (i64, i64),
}

impl Stamp {
    pub fn of(m: &fs::Metadata) -> Self {
        Stamp {
            dev: m.dev(),
            ino: m.ino(),
            size: m.size(),
            mtime: (m.mtime(), m.mtime_nsec()),
        }
    }
}

impl Entry {
    pub fn stamp(&self) -> Stamp {
        Stamp {
            dev: self.dev,
            ino: self.ino,
            size: self.size,
            mtime: self.mtime,
        }
    }
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

fn is_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_dir())
}

/// Folder entries sorted by name (Python's `sorted(path.iterdir())`).
fn sorted_dir(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut out = fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    out.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    Ok(out)
}

fn name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn stat_entry(
    blob: PathBuf,
    errors: &mut Vec<String>,
    place: &str,
    kind: Kind,
    repo: Option<String>,
) -> Option<Entry> {
    match fs::metadata(&blob) {
        Ok(m) => Some(Entry {
            size: m.size(),
            dev: m.dev(),
            ino: m.ino(),
            nlink: m.nlink(),
            mtime: (m.mtime(), m.mtime_nsec()),
            path: blob,
            kind,
            repo,
        }),
        Err(e) => {
            errors.push(format!("{place}: {}", os_error(&e, &blob)));
            None
        }
    }
}

/// Every real blob under `root`, shared store first. Sidecars (anything with a dot), symlinks and
/// non-regular files are never blobs; shared-store names must look like a hash.
pub(crate) fn collect_blobs(root: &Path, errors: &mut Vec<String>) -> Vec<Entry> {
    let mut entries = Vec::new();
    let store = root.join("blobs");
    if is_dir(&store) {
        let sidedirs = sorted_dir(&store).unwrap_or_else(|e| {
            errors.push(format!("shared store: {}", os_error(&e, &store)));
            Vec::new()
        });
        for sidedir in sidedirs.into_iter().filter(|d| is_dir(d)) {
            let side = name(&sidedir);
            let blobs = match sorted_dir(&sidedir) {
                Ok(b) => b,
                Err(e) => {
                    errors.push(format!("shared store/{side}: {}", os_error(&e, &sidedir)));
                    continue;
                }
            };
            for blob in blobs {
                let blob_name = name(&blob);
                if !DIGEST.is_match(&blob_name) || !is_regular_file(&blob) {
                    continue;
                }
                let place = format!("shared store/{side}/{blob_name}");
                entries.extend(stat_entry(blob, errors, &place, Kind::Shared, None));
            }
        }
    }
    let repos = sorted_dir(root).unwrap_or_else(|e| {
        errors.push(format!("cache root: {}", os_error(&e, root)));
        Vec::new()
    });
    for repo in repos {
        let repo_name = name(&repo);
        if !is_dir(&repo) || repo_name == "blobs" || repo_name == ".locks" {
            continue;
        }
        let blobs_dir = repo.join("blobs");
        if !is_dir(&blobs_dir) {
            continue;
        }
        let blobs = match sorted_dir(&blobs_dir) {
            Ok(b) => b,
            Err(e) => {
                errors.push(format!("{repo_name}/blobs: {}", os_error(&e, &blobs_dir)));
                continue;
            }
        };
        for blob in blobs {
            // Symlinks (new-layout links into the shared store) and sidecars (.incomplete, .lock, ...)
            // are not blobs and are never touched.
            if name(&blob).contains('.') || !is_regular_file(&blob) {
                continue;
            }
            entries.extend(stat_entry(
                blob,
                errors,
                &repo_name,
                Kind::PerRepo,
                Some(repo_name.clone()),
            ));
        }
    }
    entries
}

/// Entries whose size is shared by at least two distinct inodes. Only same-sized blobs can match, so
/// a unique size is never hashed: that would read hundreds of GB of weights for nothing.
pub(crate) fn hash_candidates(entries: &[Entry]) -> Vec<&Entry> {
    let mut sizes: HashMap<u64, HashSet<(u64, u64)>> = HashMap::new();
    for e in entries {
        sizes.entry(e.size).or_default().insert((e.dev, e.ino));
    }
    entries
        .iter()
        .filter(|e| sizes.get(&e.size).is_some_and(|s| s.len() >= 2))
        .collect()
}
