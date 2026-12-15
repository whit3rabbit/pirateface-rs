//! A model folder -> links in the seed folder, and a .torrent's trackers, info and magnet. Local files
//! are only read and linked, never changed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use percent_encoding::utf8_percent_encode;

use crate::bencode::{Limits, Value, decode, encode, info_span};
use crate::error::{Error, Result};
use crate::torrent::TorrentMeta;
use crate::util::paths::{repo_folder, unsafe_path};
use crate::util::skip::{is_skipped_dir, is_skipped_path};

use super::links::is_link;
#[cfg(test)]
use super::links::{NO_SYMLINKS, hardlink_list};
pub use super::links::{clear_links, link, link_under};

const HF_HUB: [&str; 3] = ["models--", "datasets--", "spaces--"];

fn link_err(msg: String) -> Error {
    Error::Refused(msg)
}

/// A link inside `src` may be read through when its target stays inside `src`, or is a hub-cache blob
/// of the repo `src` is a snapshot of: `<cache>/models--a--b/blobs/<hash>`, or (huggingface_hub 1.32+)
/// the cache-wide `<cache>/blobs/<2ch>/<name>` that blob links on to. Anything else is refused.
fn allowed_link(link: &Path, target: &Path, src: &Path) -> bool {
    if target.starts_with(src) {
        return true;
    }
    let Some(model_dir) = snapshot_repo(src) else {
        return false;
    };
    let blobs = model_dir.join("blobs");
    if target.parent() == Some(blobs.as_path()) {
        return true;
    }
    // The first hop must still be the repo's own blobs folder; only the blob may lead on.
    let first_hop = std::fs::read_link(link)
        .ok()
        .and_then(|t| link.parent()?.join(t).parent().map(Path::to_path_buf))
        .and_then(|d| std::fs::canonicalize(d).ok());
    let shared = model_dir.parent().map(|hub| hub.join("blobs"));
    first_hop.as_deref() == Some(blobs.as_path())
        && shared.is_some_and(|s| target.parent().and_then(Path::parent) == Some(s.as_path()))
}

/// The repo folder (`models--a--b`) when `src` is inside one of its snapshots.
fn snapshot_repo(src: &Path) -> Option<PathBuf> {
    let mut p = src;
    while let Some(parent) = p.parent() {
        if p.file_name().is_some_and(|n| n == "snapshots") {
            let named = parent
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| HF_HUB.iter().any(|h| n.starts_with(h)));
            return named.then(|| parent.to_path_buf());
        }
        p = parent;
    }
    None
}

/// Why these torrent paths can't be written as-is everywhere: unsafe names, or names (file or folder)
/// that differ only in case. Refused, not renamed: renaming changes the files.
pub fn unportable(paths: &[String]) -> Vec<String> {
    let (mut problems, mut seen) = (Vec::new(), HashMap::new());
    for rel in paths {
        if let Some(why) = unsafe_path(rel, true) {
            problems.push(why);
        }
        let parts: Vec<&str> = rel.split('/').collect();
        for i in 1..=parts.len() {
            let prefix = parts[..i].join("/");
            let first = seen
                .entry(crate::util::paths::casefold(&prefix))
                .or_insert_with(|| prefix.clone());
            if *first != prefix {
                problems.push(format!("{prefix} and {first}: names differ only in case"));
            }
        }
    }
    let mut once = HashSet::new();
    problems.retain(|p| once.insert(p.clone()));
    problems
}

/// Link the model files in `src` into `dest`. Returns (included, skipped), both sorted.
pub fn stage(src: &Path, dest: &Path) -> Result<(Vec<String>, Vec<String>)> {
    let root = std::fs::canonicalize(src).map_err(|e| Error::io(src, e))?;
    // src is dest: the files are already where the torrent is built from. Clearing "old links" there
    // would remove the source's own links, so it is decided before anything is cleared.
    let same = std::fs::canonicalize(dest).is_ok_and(|d| d == root);
    if !same {
        clear_links(dest);
    }
    let (mut included, mut skipped, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
    let mut stack = vec![(src.to_path_buf(), String::new())];
    while let Some((dir, rel_dir)) = stack.pop() {
        // Links are followed (the hub cache is links), but a folder reached twice is listed once.
        let real = std::fs::canonicalize(&dir).map_err(|e| Error::io(&dir, e))?;
        if !seen.insert(real) {
            continue;
        }
        let entries = std::fs::read_dir(&dir).map_err(|e| Error::io(&dir, e))?;
        for e in entries {
            let e = e.map_err(|e| Error::io(&dir, e))?;
            let p = e.path();
            let name = e.file_name().into_string().map_err(|n| {
                Error::Invalid(format!("{}: name {n:?} is not UTF-8", dir.display()))
            })?;
            let rel = if rel_dir.is_empty() {
                name
            } else {
                format!("{rel_dir}/{name}")
            };
            let linked = is_link(&p);
            let resolved = if linked {
                std::fs::canonicalize(&p).ok()
            } else {
                None
            };
            if p.is_dir() {
                if linked
                    && !resolved
                        .as_deref()
                        .is_some_and(|t| allowed_link(&p, t, &root))
                {
                    if is_skipped_dir(&rel) {
                        continue; // a skipped tree: left out, not refused
                    }
                    return Err(link_err(format!(
                        "{} links outside the model folder",
                        p.display()
                    )));
                }
                stack.push((p, rel));
                continue;
            }
            if is_skipped_path(&rel) {
                skipped.push(rel);
                continue;
            }
            if linked
                && !resolved
                    .as_deref()
                    .is_some_and(|t| allowed_link(&p, t, &root))
            {
                return Err(link_err(format!(
                    "{} links outside the model folder",
                    p.display()
                )));
            }
            if p.is_file() {
                included.push(rel);
            }
        }
    }
    included.sort();
    skipped.sort();
    let problems = unportable(&included);
    if !problems.is_empty() {
        return Err(link_err(format!(
            "rename or remove these files first:\n    {}",
            problems[..problems.len().min(20)].join("\n    ")
        )));
    }
    if !same {
        let abs = std::path::absolute(src).map_err(|e| Error::io(src, e))?;
        for rel in &included {
            link_under(dest, rel, &abs.join(rel))?;
        }
    }
    Ok((included, skipped))
}

/// Link the files of a listed torrent that `src` already has. Returns how many.
pub fn link_existing(src: &Path, dest: &Path, paths: &[String]) -> Result<usize> {
    let has = |p: &String| src.join(p).is_file();
    if std::fs::canonicalize(src).ok() == std::fs::canonicalize(dest).ok() && dest.exists() {
        return Ok(paths.iter().filter(|p| has(p)).count());
    }
    clear_links(dest);
    let abs = std::path::absolute(src).map_err(|e| Error::io(src, e))?;
    let found: Vec<&String> = paths.iter().filter(|p| has(p)).collect();
    for p in &found {
        link_under(dest, p, &abs.join(p))?;
    }
    Ok(found.len())
}

/// The seed folder for a repo: author--model. An old `<model>` folder that already holds this torrent
/// keeps its place, so a client seeding from it is not disturbed.
pub fn seeds_folder(seeds: &Path, repo: &str, v1: &str) -> PathBuf {
    let model = repo.split('/').nth(1).unwrap_or(repo);
    let old = seeds.join(model);
    let holds = std::fs::read_dir(&old)
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| {
            e.path().extension().is_some_and(|x| x == "torrent")
                && std::fs::read(e.path())
                    .ok()
                    .and_then(|d| TorrentMeta::parse(&d).ok())
                    .is_some_and(|m| m.info_hash_v1 == v1)
        });
    if holds {
        old
    } else {
        seeds.join(repo_folder(repo))
    }
}

/// The same torrent (same info bytes, so the same infohashes) announcing to `trackers`.
pub fn with_trackers(data: &[u8], trackers: &[String]) -> Result<Vec<u8>> {
    let bad = |e: String| Error::Unreadable(format!("not a .torrent ({e})"));
    let limits = Limits::default();
    let span = info_span(data, limits)
        .map_err(|e| bad(e.to_string()))?
        .ok_or_else(|| bad("no info".into()))?;
    let Value::Dict(mut top) = decode(data, limits).map_err(|e| bad(e.to_string()))? else {
        return Err(bad("not a dict".into()));
    };
    let first = trackers
        .first()
        .ok_or_else(|| Error::Invalid("no trackers".into()))?;
    top.insert(b"announce".to_vec(), Value::str(first));
    top.insert(
        b"announce-list".to_vec(),
        Value::List(
            trackers
                .iter()
                .map(|t| Value::List(vec![Value::str(t)]))
                .collect(),
        ),
    );
    // The info dict is spliced back as the exact bytes it came in, never re-encoded.
    let mut out = b"d".to_vec();
    for (k, v) in &top {
        out.extend_from_slice(&encode(&Value::Bytes(k.clone())));
        if k == b"info" {
            out.extend_from_slice(&data[span.clone()]);
        } else {
            out.extend_from_slice(&encode(v));
        }
    }
    out.push(b'e');
    Ok(out)
}

pub fn magnet(v1: &str, v2: Option<&str>, name: Option<&str>, trackers: &[String]) -> String {
    let q = |s: &str| utf8_percent_encode(s, crate::index::shards::QUOTE).to_string();
    let mut m = format!("magnet:?xt=urn:btih:{v1}");
    if let Some(v2) = v2 {
        m += &format!("&xt=urn:btmh:1220{v2}");
    }
    if let Some(n) = name {
        m += &format!("&dn={}", q(n));
    }
    for t in trackers {
        m += &format!("&tr={}", q(t));
    }
    m
}

#[cfg(test)]
#[path = "package_tests.rs"]
mod tests;
