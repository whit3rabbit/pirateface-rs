//! A model folder -> links in the seed folder, and a .torrent's trackers, info and magnet. Local files
//! are only read and linked, never changed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use percent_encoding::utf8_percent_encode;
use regex::Regex;

use crate::bencode::{Limits, Value, decode, encode, info_span};
use crate::error::{Error, Result};
use crate::torrent::TorrentMeta;
use crate::util::paths::{repo_folder, unsafe_path};

/// Hidden paths (.git, .cache, .env), keys and partial downloads stay out of the torrent. Wider than the
/// Python client's list: SSH keys of every type, PKCS#12 bundles, and credential and token files (exact
/// names, so tokenizer.json stays) would otherwise land in a public torrent.
static SKIP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(^|/)(\.|__pycache__/|id_(rsa|dsa|ecdsa|ed25519)|(credentials\.json|token)$)",
        r"|\.(pem|key|p12|pfx|incomplete|lock|part)$"
    ))
    .expect("static regex")
});

const HF_HUB: [&str; 3] = ["models--", "datasets--", "spaces--"];

fn link_err(msg: String) -> Error {
    Error::Refused(msg)
}

/// A link inside `src` may be read through when its target stays inside `src`, or is a hub-cache blob
/// (<cache>/models--a--b/blobs/<hash>) of the repo `src` is a snapshot of. Anything else is refused.
fn allowed_link(target: &Path, src: &Path) -> bool {
    if target.starts_with(src) {
        return true;
    }
    let Some(parent) = target
        .parent()
        .filter(|p| p.file_name().is_some_and(|n| n == "blobs"))
    else {
        return false;
    };
    let Some(model_dir) = parent.parent() else {
        return false;
    };
    let named = model_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| HF_HUB.iter().any(|h| n.starts_with(h)));
    named && model_dir.join("snapshots").is_dir() && src.starts_with(model_dir.join("snapshots"))
}

fn is_link(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

/// Symlink `dest` to `target`, or hard-link where symlinks need rights (Windows without Developer
/// Mode). A real file already at `dest` is kept: it is the file itself, or one a client downloaded.
pub fn link(target: &Path, dest: &Path) -> Result<()> {
    if dest.exists() && !is_link(dest) {
        return Ok(());
    }
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| Error::io(dir, e))?;
    }
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(target, dest);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(target, dest);
    match made {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(link_err(format!("{} already exists; remove it and rerun", dest.display()))),
        Err(_) => std::fs::hard_link(target, dest).map_err(|e| {
            link_err(format!(
                "could not link {} ({e}). On Windows, turn on Developer Mode (Settings > System > For developers), or use an --out folder on the same drive as the model",
                dest.display()
            ))
        }),
    }
}

/// Remove links an earlier run left under `dest`, and the folders that empties. Real files stay, and a
/// linked folder is never walked: the link is removed, what it points to is untouched.
pub fn clear_links(dest: &Path) {
    if !dest.is_dir() || is_link(dest) {
        return;
    }
    fn walk(d: &Path, dirs: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(d) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            match e.file_type() {
                // Every link goes, folder links too (Python keeps those): a kept folder link would
                // let the next `link()` write through it, outside the seed folder. Only the link is
                // removed, never what it points to; Windows removes a folder link with remove_dir.
                Ok(t) if t.is_symlink() => {
                    let _ = std::fs::remove_file(&p).or_else(|_| std::fs::remove_dir(&p));
                }
                Ok(t) if t.is_dir() => {
                    walk(&p, dirs);
                    dirs.push(p);
                }
                _ => {}
            }
        }
    }
    let mut dirs = Vec::new();
    walk(dest, &mut dirs);
    for d in dirs {
        let _ = std::fs::remove_dir(d); // only empty folders go
    }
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
    clear_links(dest);
    let root = std::fs::canonicalize(src).map_err(|e| Error::io(src, e))?;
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
                if linked && !resolved.as_deref().is_some_and(|t| allowed_link(t, &root)) {
                    if SKIP.is_match(&format!("{rel}/")) {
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
            if SKIP.is_match(&rel) {
                skipped.push(rel);
                continue;
            }
            if linked && !resolved.as_deref().is_some_and(|t| allowed_link(t, &root)) {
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
    let same = std::fs::canonicalize(dest).is_ok_and(|d| d == root);
    if !same {
        // src is dest: the files are already where the torrent is built from (links would loop).
        let abs = std::path::absolute(src).map_err(|e| Error::io(src, e))?;
        for rel in &included {
            link(&abs.join(rel), &dest.join(rel))?;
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
        link(&abs.join(p), &dest.join(p))?;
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
