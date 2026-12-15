//! Which listed quant a local folder holds. One revision can have a torrent per quant, and two
//! revisions can share a quant's file names with different contents: ties are settled by the
//! candidate .torrent's own piece hashes, read at a bounded cost (first and last piece of a file).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::api::{Quant, SiteAnswer, SiteClient};
use crate::bencode::{Limits, Value, decode};
use crate::torrent::hybrid::MAX_PIECE_LENGTH;
use crate::torrent::hybrid::merkle::{BLOCK, Hash, ZERO, merkle, merkle_width};
use crate::util::paths::unsafe_here;
use crate::util::patterns::WEIGHT;

/// Every file under `src`, "/"-separated and relative. Linked folders are not entered.
pub fn all_files(src: &Path) -> Vec<String> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let Ok(name) = e.file_name().into_string() else {
                continue;
            };
            let r = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            match e.file_type() {
                Ok(t) if t.is_dir() => walk(&e.path(), &r, out),
                Ok(_) => out.push(r),
                Err(_) => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(src, "", &mut out);
    out
}

/// The weight files among `paths` that `src` has.
pub fn weights(src: &Path, paths: &[String]) -> BTreeSet<String> {
    paths
        .iter()
        .filter(|p| unsafe_here(p).is_none() && WEIGHT.is_match(p) && src.join(p).is_file())
        .cloned()
        .collect()
}

fn read_at(file: &Path, start: u64, len: u64) -> Option<Vec<u8>> {
    let mut f = std::fs::File::open(file).ok()?;
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.take(len).read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn block_hashes(file: &Path, start: u64, count: u64) -> Option<Vec<Hash>> {
    let data = read_at(file, start, count * BLOCK as u64)?;
    Some(
        data.chunks(BLOCK)
            .map(|b| Sha256::digest(b).into())
            .collect(),
    )
}

fn tree_leaf<'a>(info: &'a Value, parts: &[&str]) -> Option<&'a Value> {
    let mut node = info.get("file tree")?;
    for p in parts {
        node = node.as_dict()?.get(p.as_bytes())?;
    }
    node.as_dict()?.get(&b""[..])
}

/// (first piece, piece count, zero-padded last piece) of a file among the v1 pieces, or None when the
/// pieces cross file edges (no BEP 47 pads), so the file's own bytes cannot reproduce them.
fn v1_span(info: &Value, parts: &[&str], plen: u64) -> Option<(u64, u64, bool)> {
    info.get("pieces")?;
    let pieces_of = |len: u64| len.div_ceil(plen);
    let Some(entries) = info.get("files").and_then(Value::as_list) else {
        let len = u64::try_from(info.get("length")?.as_int()?).ok()?;
        return Some((0, pieces_of(len), false));
    };
    let is_pad = |e: &Value| {
        e.get("attr")
            .and_then(Value::as_bytes)
            .is_some_and(|a| a.contains(&b'p'))
    };
    let mut start = 0u64;
    for (i, e) in entries.iter().enumerate() {
        if is_pad(e) {
            continue;
        }
        let len = u64::try_from(e.get("length")?.as_int()?).ok()?;
        let after = entries.get(i + 1);
        let padded_after = after.is_some_and(is_pad);
        let path: Vec<&str> = e
            .get("path")?
            .as_list()?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        if path == parts {
            if !len.is_multiple_of(plen) && !padded_after && after.is_some() {
                return None;
            }
            return Some((start, pieces_of(len), padded_after));
        }
        if !len.is_multiple_of(plen) && !padded_after {
            return None;
        }
        start = start.checked_add(pieces_of(len))?;
    }
    None
}

fn v1_agrees(file: &Path, info: &Value, size: u64, parts: &[&str], plen: u64) -> Option<bool> {
    let pieces = info.get("pieces")?.as_bytes()?;
    let (start, count, padded) = v1_span(info, parts, plen)?;
    if count == 0 || start.checked_add(count)? as usize > pieces.len() / 20 {
        return None;
    }
    for index in BTreeSet::from([0, count.saturating_sub(1)]) {
        let off = index.checked_mul(plen)?;
        if off >= size {
            return None;
        }
        let mut region = read_at(file, off, plen.min(size - off))?;
        if padded && (region.len() as u64) < plen {
            region.resize(plen as usize, 0);
        }
        let at = usize::try_from(start.checked_add(index)?.checked_mul(20)?).ok()?;
        if at + 20 > pieces.len() {
            return None;
        }
        if Sha1::digest(&region)[..] != pieces[at..at + 20] {
            return Some(false);
        }
    }
    Some(true)
}

/// Whether the candidate .torrent's hashes for `path` agree with the local file (None: cannot tell).
/// v2 piece layers at the first and last piece, a file of one piece against its pieces root, else v1.
pub fn piece_agrees(torrent: &Value, path: &str, src: &Path) -> Option<bool> {
    if unsafe_here(path).is_some() {
        return None;
    }
    let info = torrent.get("info")?;
    let plen = u64::try_from(info.get("piece length")?.as_int()?).ok()?;
    if !plen.is_power_of_two() || !(BLOCK as u64..=MAX_PIECE_LENGTH).contains(&plen) {
        return None;
    }
    let file = src.join(path);
    let size = std::fs::metadata(&file).ok()?.len();
    if size == 0 {
        return None;
    }
    let parts: Vec<&str> = path.split('/').collect();
    let leaf = tree_leaf(info, &parts).or_else(|| {
        // A single-file torrent names its one file after the torrent.
        info.get("files")
            .is_none()
            .then(|| tree_leaf(info, &[info.get("name")?.as_str()?]))
            .flatten()
    });
    let root = leaf
        .and_then(|l| l.get("pieces root"))
        .and_then(Value::as_bytes);
    let per_piece = plen / BLOCK as u64;
    if let Some(root) = root {
        if size <= plen {
            return Some(
                merkle(&block_hashes(&file, 0, size.div_ceil(BLOCK as u64))?, ZERO)[..] == *root,
            );
        }
        if let Some(layer) = torrent
            .get("piece layers")
            .and_then(|l| l.as_dict()?.get(root))
            .and_then(Value::as_bytes)
        {
            let first = merkle(&block_hashes(&file, 0, per_piece)?, ZERO);
            let last_start =
                (size.div_ceil(BLOCK as u64) - 1) / per_piece * per_piece * BLOCK as u64;
            let last = merkle_width(
                &block_hashes(&file, last_start, per_piece)?,
                ZERO,
                per_piece as usize,
            );
            return Some(
                layer.len() >= 32 && layer[..32] == first && layer[layer.len() - 32..] == last,
            );
        }
    }
    v1_agrees(&file, info, size, &parts, plen)
}

/// Path -> length of the torrent's file entries.
fn entry_sizes(info: &Value) -> BTreeMap<String, u64> {
    let Some(list) = info.get("files").and_then(Value::as_list) else {
        let mut map = BTreeMap::new();
        if let (Some(name), Some(len)) = (
            info.get("name").and_then(Value::as_str),
            info.get("length")
                .and_then(Value::as_int)
                .and_then(|n| u64::try_from(n).ok()),
        ) {
            map.insert(name.to_owned(), len);
        }
        return map;
    };
    list.iter()
        .filter_map(|e| {
            let path: Vec<&str> = e
                .get("path")?
                .as_list()?
                .iter()
                .filter_map(Value::as_str)
                .collect();
            let len = u64::try_from(e.get("length")?.as_int()?).ok()?;
            Some((path.join("/"), len))
        })
        .collect()
}

pub async fn torrent_file(
    site: &SiteClient,
    repo: &str,
    quant: Option<&str>,
) -> crate::Result<Option<Vec<u8>>> {
    match site.lookup(repo, quant).await? {
        SiteAnswer::Found(e) => match e.torrent.as_deref() {
            Some(p) => site.torrent_bytes(p).await,
            None => Ok(None),
        },
        _ => Ok(None),
    }
}

/// Whether `src` holds what this quant publishes: every shared weight file's size and hashes are
/// checked (a new revision can match the first file and differ in a later one).
async fn quant_holds(site: &SiteClient, repo: &str, src: &Path, q: &Quant) -> Option<bool> {
    let paths: Vec<String> = q.files.iter().map(|f| f.path.clone()).collect();
    let shared = weights(src, &paths);
    if shared.is_empty() {
        return None;
    }
    let data = torrent_file(site, repo, Some(&q.quant)).await.ok()??;
    let torrent = decode(&data, Limits::default()).ok()?;
    let sizes = entry_sizes(torrent.get("info")?);
    for p in &shared {
        if sizes
            .get(p)
            .is_some_and(|&l| std::fs::metadata(src.join(p)).map(|m| m.len()).ok() != Some(l))
        {
            return Some(false);
        }
    }
    let mut verified = false;
    for p in &shared {
        match piece_agrees(&torrent, p, src) {
            Some(false) => return Some(false),
            Some(true) => verified = true,
            None => {}
        }
    }
    verified.then_some(true)
}

/// The listed quant whose weight files `src` has most of, or None for the default torrent.
pub async fn matching_quant(site: &SiteClient, repo: &str, src: &Path) -> Option<String> {
    let Ok(SiteAnswer::Found(entry)) = site.lookup(repo, None).await else {
        return None;
    };
    let held: Vec<(&Quant, usize)> = entry
        .quants
        .iter()
        .map(|q| {
            let paths: Vec<String> = q.files.iter().map(|f| f.path.clone()).collect();
            (q, weights(src, &paths).len())
        })
        .collect();
    let best = held.iter().map(|(_, n)| *n).max().unwrap_or(0);
    if entry.quants.len() <= 1 || best == 0 {
        return None;
    }
    let tied: Vec<&Quant> = held
        .iter()
        .filter(|(_, n)| *n == best)
        .map(|(q, _)| *q)
        .collect();
    if tied.len() == 1 {
        return Some(tied[0].quant.clone());
    }
    let mut undecided = Vec::new();
    for q in &tied {
        match quant_holds(site, repo, src, q).await {
            Some(true) => return Some(q.quant.clone()),
            None => undecided.push(q),
            Some(false) => {}
        }
    }
    Some(if undecided.len() == 1 {
        undecided[0].quant.clone()
    } else {
        tied[0].quant.clone()
    })
}
