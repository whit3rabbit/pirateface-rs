//! The Smart Seeding directory's state: which files this command placed there, and what it may evict.
//!
//! The manifest (`state.json`, the Python client's format) is the only record of ownership: eviction
//! deletes a file only when a manifest entry names it and the plan's evict list names it too, so
//! nothing outside the node's own placements is ever touched. Every path is re-checked against the
//! Smart Seeding directory, with symlinks resolved, at delete time and whenever bytes are counted.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::util::atomic::write_bytes;
use crate::util::paths::unsafe_path;

pub const MANIFEST: &str = "state.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeldFile {
    /// The file's path inside its torrent (what the plan names).
    pub path: String,
    pub file_root: String,
    pub infohash: String,
    pub repo_id: String,
    /// The folder the torrent writes under the Smart Seeding directory.
    pub torrent_name: String,
    pub size_bytes: i64,
    /// True when the file is only partly on disk: `size_bytes` is then the on-disk size when recorded.
    #[serde(default)]
    pub partial: bool,
}

#[derive(Debug, Clone)]
pub struct Store {
    pub fleet_dir: PathBuf,
    pub entries: Vec<HeldFile>,
}

#[derive(Deserialize)]
struct Manifest {
    entries: Vec<HeldFile>,
}

impl Store {
    pub fn new(fleet_dir: impl Into<PathBuf>) -> Self {
        Store {
            fleet_dir: fleet_dir.into(),
            entries: Vec::new(),
        }
    }

    /// Read the manifest; an empty Smart Seeding directory holds nothing. A manifest that cannot be read
    /// is an error: the command refuses to run rather than guess what it owns.
    pub fn load(&mut self) -> Result<()> {
        let manifest = self.fleet_dir.join(MANIFEST);
        if !manifest.exists() {
            return Ok(());
        }
        let refuse = |e: &dyn std::fmt::Display| {
            Error::Unreadable(format!(
                "could not read the Smart Seeding directory's manifest ({}): {e}",
                manifest.display()
            ))
        };
        let text = std::fs::read_to_string(&manifest).map_err(|e| refuse(&e))?;
        let body: Manifest = serde_json::from_str(&text).map_err(|e| refuse(&e))?;
        self.entries = body.entries;
        Ok(())
    }

    /// Write the manifest atomically, indented one space as the Python client writes it.
    pub fn save(&self) -> Result<()> {
        let body = serde_json::json!({ "entries": self.entries });
        let mut out = Vec::new();
        let fmt = serde_json::ser::PrettyFormatter::with_indent(b" ");
        let mut ser = serde_json::Serializer::with_formatter(&mut out, fmt);
        Value::serialize(&body, &mut ser)
            .map_err(|e| Error::Other(format!("could not encode the manifest: {e}")))?;
        write_bytes(&self.fleet_dir.join(MANIFEST), &out, None)
    }

    /// The distinct file roots held, falling back to the infohash when a plan carried no file root:
    /// what the plan's `holding` parameter asks with. Partials are left out: they are not usable files,
    /// and the plan must ask the node to fetch them again.
    pub fn held_roots(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.entries
            .iter()
            .filter(|e| !e.partial)
            .map(|e| {
                if e.file_root.is_empty() {
                    e.infohash.clone()
                } else {
                    e.file_root.clone()
                }
            })
            .filter(|r| seen.insert(r.clone()))
            .collect()
    }
}

/// The held entries the plan's evict list names, by file root, infohash or `infohash/path`.
pub fn evictable(entries: &[HeldFile], evict: &[String]) -> Vec<HeldFile> {
    let named: HashSet<&str> = evict.iter().map(String::as_str).collect();
    entries
        .iter()
        .filter(|e| {
            named.contains(e.file_root.as_str())
                || named.contains(e.infohash.as_str())
                || named.contains(format!("{}/{}", e.infohash, e.path).as_str())
        })
        .cloned()
        .collect()
}

/// Where an entry's file lives: `<fleet_dir>/<torrent_name>/<path>`. None when either part could leave
/// the folder by itself (empty parts, `.`, `..`, backslashes, absolute paths): such an entry was not
/// written by this command and is never touched.
pub fn file_path(fleet_dir: &Path, entry: &HeldFile) -> Option<PathBuf> {
    if unsafe_path(&entry.torrent_name, false).is_some()
        || unsafe_path(&entry.path, false).is_some()
    {
        return None;
    }
    let mut p = fleet_dir.to_path_buf();
    for part in entry.torrent_name.split('/').chain(entry.path.split('/')) {
        p.push(part);
    }
    Some(p)
}

/// True when the entry's file is a regular file still inside the Smart Seeding directory once every
/// symlink is resolved: the one check every delete and every byte count goes through.
pub fn on_disk(fleet_dir: &Path, entry: &HeldFile) -> bool {
    let (Some(path), Ok(root)) = (file_path(fleet_dir, entry), fleet_dir.canonicalize()) else {
        return false;
    };
    match path.canonicalize() {
        Ok(real) => real.starts_with(&root) && real.is_file(),
        Err(_) => false,
    }
}

/// Bytes one held file occupies inside the Smart Seeding directory: nothing when it is gone, what is on
/// disk now for a partial (its entry records the size at record time), else its recorded size. Budget
/// counts and eviction both use this, so evicting a file frees exactly what it was counted as.
pub fn held_bytes(fleet_dir: &Path, entry: &HeldFile) -> i64 {
    if !on_disk(fleet_dir, entry) {
        return 0;
    }
    if !entry.partial {
        return entry.size_bytes;
    }
    file_path(fleet_dir, entry)
        .and_then(|p| std::fs::metadata(p).ok())
        .map_or(entry.size_bytes, |m| {
            i64::try_from(m.len()).unwrap_or(i64::MAX)
        })
}

/// Bytes the held files occupy inside the Smart Seeding directory; files that are gone count nothing.
pub fn occupied_bytes(fleet_dir: &Path, entries: &[HeldFile]) -> i64 {
    entries
        .iter()
        .fold(0i64, |t, e| t.saturating_add(held_bytes(fleet_dir, e)))
}

/// Delete one held file, only when it resolves inside the Smart Seeding directory. Returns whether a
/// file was removed. The link itself is removed, never what a symlink points at.
pub fn remove(fleet_dir: &Path, entry: &HeldFile) -> Result<bool> {
    if !on_disk(fleet_dir, entry) {
        return Ok(false);
    }
    let (Some(path), Ok(root)) = (file_path(fleet_dir, entry), fleet_dir.canonicalize()) else {
        return Ok(false);
    };
    // Unlink through the resolved parent folder, so a folder swapped for a symlink after the check
    // above still cannot point the delete outside the Smart Seeding directory.
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(false);
    };
    let parent = parent.canonicalize().map_err(|e| Error::io(parent, e))?;
    if !parent.starts_with(&root) {
        return Ok(false);
    }
    let target = parent.join(name);
    std::fs::remove_file(&target).map_err(|e| Error::io(&target, e))?;
    Ok(true)
}
