//! `pf dedupe`: find Hugging Face cache blobs stored twice, and optionally hardlink them.
//!
//! Since huggingface_hub v1.32, downloads go through a cache-wide shared blob store
//! (`hub/blobs/<2-char>/<xet-hash>`), keyed by Xet hash rather than content sha256. Older downloads
//! keep per-repo `blobs/` folders keyed by etag. The same file can then be stored twice. `scan`
//! reports that; `apply` replaces each duplicated per-repo blob with a hardlink to the shared blob of
//! the same content. Snapshot symlinks keep working: they point at per-repo blob paths, which stay
//! valid as hardlinks.
//!
//! Blobs with more than one link are "pinned" (another hardlink, e.g. a seed folder, keeps the inode
//! alive), so replacing them reclaims nothing: they are reported and never touched.
//!
//! Unix only: the checks rely on inode numbers and link counts, which stable Rust exposes only there.

#[cfg(unix)]
mod candidates;
#[cfg(unix)]
mod compare;
mod report;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

pub use report::{applied_lines, report_lines};

/// A per-repo blob whose content is already in the shared store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dup {
    pub repo: String,
    pub blob: PathBuf,
    pub size: u64,
    pub sha256: String,
    pub nlink: u64,
}

/// One per-repo blob in a duplicate group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupFile {
    pub repo: String,
    pub blob: PathBuf,
    pub size: u64,
    pub nlink: u64,
}

/// Per-repo blobs with the same content and no shared-store copy. `files[0]` is the one kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub sha256: String,
    pub files: Vec<GroupFile>,
}

impl Group {
    /// Bytes this group can reclaim: every file after the kept one, unless pinned.
    pub fn reclaimable(&self) -> u64 {
        self.files
            .iter()
            .skip(1)
            .filter(|f| f.nlink <= 1)
            .map(|f| f.size)
            .sum()
    }
}

/// What a scan of the cache found.
#[derive(Debug)]
pub struct Scan {
    pub root: PathBuf,
    pub store_files: usize,
    pub store_bytes: u64,
    pub per_repo_files: usize,
    pub per_repo_bytes: u64,
    pub dups: Vec<Dup>,
    pub groups: Vec<Group>,
    /// Paths that could not be listed, stat'd or read, as `<where>: <error>`.
    pub errors: Vec<String>,
    /// digest -> shared store path. Private so a `Scan` only comes from `scan`.
    #[cfg_attr(not(unix), allow(dead_code))]
    shared: HashMap<String, PathBuf>,
    /// Every hashed blob as it was listed: `apply` touches only blobs and targets still like this.
    #[cfg(unix)]
    stamps: HashMap<PathBuf, candidates::Stamp>,
}

/// Linked counts from `apply`: (done, attempted) for shared-store duplicates and for group files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Applied {
    pub shared: (usize, usize),
    pub groups: (usize, usize),
}

impl Scan {
    /// Shared-store duplicates that can be replaced (not pinned).
    pub fn reclaim(&self) -> u64 {
        self.dups
            .iter()
            .filter(|d| d.nlink <= 1)
            .map(|d| d.size)
            .sum()
    }

    pub fn group_reclaim(&self) -> u64 {
        self.groups.iter().map(Group::reclaimable).sum()
    }

    /// (files, bytes) of pinned shared-store duplicates.
    pub fn pinned_dups(&self) -> (usize, u64) {
        let pinned = self.dups.iter().filter(|d| d.nlink > 1);
        (pinned.clone().count(), pinned.map(|d| d.size).sum())
    }

    /// (files, bytes) of pinned non-kept group files.
    pub fn pinned_group_files(&self) -> (usize, u64) {
        let pinned = self
            .groups
            .iter()
            .flat_map(|g| g.files.iter().skip(1))
            .filter(|f| f.nlink > 1);
        (pinned.clone().count(), pinned.map(|f| f.size).sum())
    }

    /// Nothing to link.
    pub fn is_clean(&self) -> bool {
        self.dups.is_empty() && self.groups.is_empty()
    }
}

/// The cache root `pf dedupe` uses without `--cache`.
pub fn default_root() -> PathBuf {
    crate::config::hf_hub_cache()
}

/// Scan `root` (a Hugging Face hub cache). Read-only.
#[cfg(unix)]
pub fn scan(root: &Path) -> Result<Scan> {
    let root = crate::origin::python_path(root);
    if !root.is_dir() {
        return Err(Error::NotFound(format!(
            "Hugging Face cache not found at {}",
            root.display()
        )));
    }
    let mut errors = Vec::new();
    let entries = candidates::collect_blobs(&root, &mut errors);
    let (mut store_files, mut store_bytes, mut per_repo_files, mut per_repo_bytes) = (0, 0, 0, 0);
    for e in &entries {
        if e.kind == candidates::Kind::Shared {
            store_files += 1;
            store_bytes += e.size;
        } else {
            per_repo_files += 1;
            per_repo_bytes += e.size;
        }
    }
    let (shared, by_digest, stamps) = compare::hash_entries(&entries, &mut errors);
    let (dups, groups) = compare::find_duplicates(&by_digest, &shared);
    Ok(Scan {
        root,
        store_files,
        store_bytes,
        per_repo_files,
        per_repo_bytes,
        dups,
        groups,
        errors,
        shared,
        stamps,
    })
}

#[cfg(not(unix))]
pub fn scan(_root: &Path) -> Result<Scan> {
    Err(Error::Invalid(
        "pf dedupe needs Linux or macOS (it checks inode numbers and hardlink counts)".into(),
    ))
}

/// Hardlink every unpinned duplicate: shared-store duplicates onto the store blob, then group files
/// onto each group's kept file. Pinned files, and any blob or target that changed since the scan, are
/// left alone. Each skipped file is reported via `skip`.
#[cfg(unix)]
pub fn apply(scan: &Scan, skip: &mut dyn FnMut(String)) -> Applied {
    let mut out = Applied::default();
    for d in scan.dups.iter().filter(|d| d.nlink <= 1) {
        out.shared.1 += 1;
        let linked = scan
            .shared
            .get(&d.sha256)
            .is_some_and(|target| compare::link_to(target, &d.blob, &scan.stamps, skip));
        if linked {
            out.shared.0 += 1;
        }
    }
    for g in &scan.groups {
        let keep = &g.files[0].blob;
        for f in g.files.iter().skip(1).filter(|f| f.nlink <= 1) {
            out.groups.1 += 1;
            if compare::link_to(keep, &f.blob, &scan.stamps, skip) {
                out.groups.0 += 1;
            }
        }
    }
    out
}

#[cfg(not(unix))]
pub fn apply(_scan: &Scan, _skip: &mut dyn FnMut(String)) -> Applied {
    Applied::default()
}
