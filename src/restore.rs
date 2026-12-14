//! `pf restore`: upload .torrent files so the site gets back a listing's missing metadata. Only the info
//! dict is sent: trackers, comments and any other decoration stay on this machine.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::api::SiteClient;
use crate::bencode::{Limits, Value, decode, info_span};
use crate::config::MAX_UPLOAD_BYTES;
use crate::error::{Error, Result};

/// A .torrent re-encoded as {info} with the info bytes kept exactly (so the infohash is unchanged), or
/// None when the bytes are not a .torrent.
pub fn scrub(data: &[u8]) -> Option<Vec<u8>> {
    let span = info_span(data, Limits::default()).ok()??;
    if !matches!(
        decode(&data[span.clone()], Limits::default()).ok()?,
        Value::Dict(_)
    ) {
        return None;
    }
    let mut out = b"d4:info".to_vec();
    out.extend_from_slice(&data[span]);
    out.push(b'e');
    Some(out)
}

/// Every .torrent under `root`, never through a link: anything reached through one is a file the user
/// did not name.
fn torrents_in(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for e in entries.flatten() {
        let Ok(kind) = e.file_type() else { continue };
        let path = e.path();
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            torrents_in(&path, out);
        } else if kind.is_file()
            && path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("torrent"))
        {
            out.push(path);
        }
    }
}

/// The files to upload: named files as given (link or not), folders walked strictly, duplicates once.
/// Returns (files, names that were not found).
pub fn collect(paths: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut files, mut missing, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
    for p in paths {
        let mut found = Vec::new();
        if p.is_dir() {
            torrents_in(p, &mut found);
            found.sort();
        } else if p.is_file() {
            found.push(p.clone());
        } else {
            missing.push(p.clone());
        }
        for f in found {
            if seen.insert(std::fs::canonicalize(&f).unwrap_or_else(|_| f.clone())) {
                files.push(f);
            }
        }
    }
    (files, missing)
}

/// Why a file is not sent, or its scrubbed bytes.
pub fn read(path: &Path) -> std::result::Result<Vec<u8>, String> {
    let len = std::fs::metadata(path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?
        .len();
    if len > MAX_UPLOAD_BYTES as u64 {
        return Err(format!("too large (>3 MB): {}", path.display()));
    }
    let data =
        std::fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    scrub(&data).ok_or_else(|| format!("skipped (not a valid .torrent): {}", file_name(path)))
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

#[derive(Debug)]
pub enum Outcome {
    Restored {
        repo: String,
        infohash: String,
    },
    NotListed,
    AlreadyHasMetadata,
    /// The key was refused: the batch stops.
    AuthFailed(String),
    Failed(u16, String),
    /// The site answered and the answer could not be read: this file failed, the batch goes on.
    Unreadable(String),
    /// A 200 whose JSON is not an object: this file failed, the batch goes on.
    Unexpected,
}

/// Upload one scrubbed .torrent. Unreachable is an Err: nothing more can be sent.
pub async fn send(site: &SiteClient, key: &str, data: Vec<u8>) -> Result<Outcome> {
    let (status, body) = match site.restore(key, data).await {
        Ok(answer) => answer,
        Err(Error::Unreadable(why)) => return Ok(Outcome::Unreadable(why)),
        Err(e) => return Err(e),
    };
    let s = |k: &str| {
        body.get(k)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned()
    };
    // The status decides first: a refused key stops the batch whatever shape its body has.
    Ok(match status {
        200 if !body.is_object() => Outcome::Unexpected,
        200 => Outcome::Restored {
            repo: s("repoId"),
            infohash: s("infohash"),
        },
        404 => Outcome::NotListed,
        409 => Outcome::AlreadyHasMetadata,
        401 | 403 => Outcome::AuthFailed(
            Some(s("error"))
                .filter(|e| !e.is_empty())
                .unwrap_or_else(|| "authentication failed".into()),
        ),
        code => Outcome::Failed(
            code,
            Some(s("error"))
                .filter(|e| !e.is_empty())
                .unwrap_or_else(|| "request failed".into()),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_keeps_info_bytes_and_drops_the_rest() {
        let t = b"d8:announce9:http://x/7:comment3:hey4:infod4:name1:ae4:salt1:xe";
        assert_eq!(scrub(t).unwrap(), b"d4:infod4:name1:aee");
        assert!(scrub(b"not bencode").is_none());
        assert!(scrub(b"d4:infoi1ee").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn collect_walks_folders_but_never_through_links() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, other) = (tmp.path().join("bt"), tmp.path().join("other"));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(dir.join("a.torrent"), "x").unwrap();
        std::fs::write(dir.join("sub/b.TORRENT"), "x").unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        std::fs::write(other.join("c.torrent"), "x").unwrap();
        std::os::unix::fs::symlink(&other, dir.join("linked")).unwrap();
        std::os::unix::fs::symlink(other.join("c.torrent"), dir.join("l.torrent")).unwrap();
        let named = other.join("c.torrent");
        let (files, missing) = collect(&[
            dir.clone(),
            named.clone(),
            dir.join("a.torrent"),
            tmp.path().join("gone"),
        ]);
        let names: Vec<_> = files
            .iter()
            .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        // A named file counts even through a link; a folder walk skips links and ignores the extension's
        // case, as Python's lower().endswith(".torrent") does; duplicates count once.
        assert_eq!(names, ["a.torrent", "b.TORRENT", "c.torrent"]);
        assert_eq!(missing, [tmp.path().join("gone")]);
    }
}
