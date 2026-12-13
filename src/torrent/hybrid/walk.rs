//! The files under a folder, following links, in torrent order.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

const MAX_DEPTH: usize = 64;

/// Relative paths (components) of every file under `root`, following links, sorted bytewise per
/// component. A top-level `.pad` folder is left out: clients write BEP 47 pad files there, and listing
/// them would change a rebuilt torrent's infohash. A link loop is refused rather than walked forever.
pub fn files_under(root: &Path) -> Result<Vec<Vec<String>>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    walk(root, &mut Vec::new(), &mut seen, &mut out)?;
    out.retain(|p| p.first().map(String::as_str) != Some(".pad"));
    out.sort();
    Ok(out)
}

fn walk(
    dir: &Path,
    rel: &mut Vec<String>,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<Vec<String>>,
) -> Result<()> {
    let real = std::fs::canonicalize(dir).map_err(|e| Error::io(dir, e))?;
    if rel.len() > MAX_DEPTH || !seen.insert(real) {
        return Err(Error::Unsafe(format!(
            "{}: a link loop or a folder nested too deep",
            dir.display()
        )));
    }
    let entries = std::fs::read_dir(dir).map_err(|e| Error::io(dir, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| Error::io(dir, e))?;
        let path = entry.path();
        let name = entry.file_name().into_string().map_err(|n| {
            Error::Invalid(format!("{}: file name {n:?} is not UTF-8", dir.display()))
        })?;
        let meta = std::fs::metadata(&path).map_err(|e| Error::io(&path, e))?;
        rel.push(name);
        if meta.is_dir() {
            walk(&path, rel, seen, out)?;
        } else if meta.is_file() {
            out.push(rel.clone());
        }
        rel.pop();
    }
    Ok(())
}
