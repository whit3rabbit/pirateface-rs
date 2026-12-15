//! File-boundary and piece checkpoints for a work lane: what an earlier run already hashed, checked
//! strictly before it is trusted. Anything that does not check out is thrown away and the job rebuilds
//! from scratch; loading never fails. The JSON matches the Python client's, partial checksum included.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::errors::WorkResult;
use super::job::Job;
use super::resumable::STATE_BYTES;
use super::state::{Lane, clear_files, write_json};
use crate::torrent::hybrid::FileHashed;
use crate::torrent::hybrid::merkle::BLOCK;

/// A file an earlier run finished: its sha256 and everything the torrent needs from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoneFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub hashed: FileHashed,
}

/// An interrupted file at a piece boundary; `sha256` is the resumable whole-file state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partial {
    pub path: String,
    pub offset: u64,
    pub v1: Vec<u8>,
    pub roots: Vec<u8>,
    pub sha256: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub done: Vec<DoneFile>,
    pub partial: Option<Partial>,
}

impl Progress {
    pub fn is_empty(&self) -> bool {
        self.done.is_empty() && self.partial.is_none()
    }
}

pub fn ceil_blocks(size: u64) -> u64 {
    size.div_ceil(BLOCK as u64)
}

impl DoneFile {
    pub fn to_json(&self) -> Value {
        let root = self.hashed.root.map(hex::encode).unwrap_or_default();
        json!({"path": self.path, "size": self.size, "sha256": self.sha256,
               "hashes": [root, hex::encode(&self.hashed.layer), hex::encode(&self.hashed.v1_pieces)]})
    }

    /// A saved entry, checked against what a file of its size must carry.
    fn from_json(v: &Value, plen: u64) -> Result<Self, String> {
        let bad = || "saved files do not match the job".to_owned();
        let path = v["path"].as_str().ok_or_else(bad)?.to_owned();
        let size = v["size"].as_u64().ok_or_else(bad)?;
        let sha256 = v["sha256"].as_str().ok_or_else(bad)?.to_owned();
        let hashes: Vec<Vec<u8>> = v["hashes"]
            .as_array()
            .filter(|h| h.len() == 3)
            .ok_or_else(bad)?
            .iter()
            .map(|h| h.as_str().and_then(|s| hex::decode(s).ok()))
            .collect::<Option<_>>()
            .ok_or_else(|| format!("invalid saved hashes for {path}"))?;
        let pieces = size.div_ceil(plen);
        let ok = sha256.len() == 64
            && hex::decode(&sha256).is_ok()
            && hashes[0].len() == if size > 0 { 32 } else { 0 }
            && hashes[1].len() as u64 == if size > plen { pieces * 32 } else { 0 }
            && hashes[2].len() as u64 == pieces * 20;
        if !ok {
            return Err(format!("invalid saved hashes for {path}"));
        }
        let root = (size > 0).then(|| {
            let mut r = [0u8; 32];
            r.copy_from_slice(&hashes[0]);
            r
        });
        Ok(DoneFile {
            path,
            size,
            sha256,
            hashed: FileHashed {
                size,
                root,
                layer: hashes[1].clone(),
                v1_pieces: hashes[2].clone(),
                sha256: None,
            },
        })
    }
}

/// Python's `json.dumps(s)` for a string (ensure_ascii): the partial checksum hashes this text.
fn py_json_str(s: &str) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            c => {
                let mut units = [0u16; 2];
                for u in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
    }
    out.push('"');
    out
}

/// sha256 of `json.dumps([path, offset, v1, roots, sha256], separators=(",", ":"))`, as Python writes it.
pub fn partial_checksum(p: &Partial) -> String {
    let text = format!(
        "[{},{},\"{}\",\"{}\",\"{}\"]",
        py_json_str(&p.path),
        p.offset,
        hex::encode(&p.v1),
        hex::encode(&p.roots),
        hex::encode(&p.sha256)
    );
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// What a checkpoint must have been saved for: the job, its piece length and the proof setting.
pub fn job_key(job: &Job, plen: u64, proofs: bool) -> Value {
    let files: Vec<Value> = job
        .sorted_files()
        .iter()
        .map(|f| json!([f.path, f.size, f.sha256]))
        .collect();
    json!([job.repo_id, job.revision, plen, proofs, files])
}

pub fn save_files(
    lane: &Lane,
    job: &Job,
    plen: u64,
    proofs: bool,
    done: &[DoneFile],
    partial: Option<&Partial>,
) -> WorkResult<()> {
    let partial = partial.map(|p| {
        json!({"path": p.path, "offset": p.offset, "v1": hex::encode(&p.v1),
               "roots": hex::encode(&p.roots), "sha256": hex::encode(&p.sha256),
               "checksum": partial_checksum(p)})
    });
    let files: Vec<Value> = done.iter().map(DoneFile::to_json).collect();
    let body = json!({"job": job_key(job, plen, proofs), "files": files, "partial": partial});
    write_json(&lane.files_path(), &body)
}

/// Keep-or-discard verdict short of a usable checkpoint.
enum Discard {
    /// Thrown away with its own message (an older format, another job).
    Quiet(&'static str),
    Unusable(String),
}

fn hex_field(p: &Value, k: &str, why: &str) -> Result<Vec<u8>, Discard> {
    p[k].as_str()
        .and_then(|s| hex::decode(s).ok())
        .ok_or_else(|| Discard::Unusable(why.into()))
}

fn parse_partial(p: &Value, entry: &Value, plen: u64) -> Result<Partial, Discard> {
    let bad = |m: &str| Discard::Unusable(m.into());
    if !p.is_object() {
        return Err(bad("invalid partial-file checkpoint"));
    }
    let (Some(path), Some(offset)) = (p["path"].as_str(), p["offset"].as_u64()) else {
        return Err(bad("partial file does not match the job"));
    };
    let partial = Partial {
        path: path.to_owned(),
        offset,
        v1: hex_field(p, "v1", "invalid partial v1 hashes")?,
        roots: hex_field(p, "roots", "invalid partial v2 roots")?,
        sha256: hex_field(p, "sha256", "invalid partial SHA-256 state")?,
    };
    if p["checksum"].as_str() != Some(partial_checksum(&partial).as_str()) {
        return Err(bad("partial-file checkpoint checksum does not match"));
    }
    if entry[0].as_str() != Some(path) {
        return Err(bad("partial file does not match the job"));
    }
    let size = entry[1].as_u64().unwrap_or(0);
    if offset == 0 || offset >= size || offset % plen != 0 {
        return Err(bad("invalid partial-file offset"));
    }
    if partial.v1.len() as u64 != offset / plen * 20 {
        return Err(bad("invalid partial v1 hashes"));
    }
    if partial.roots.len() as u64 != offset / plen * 32 {
        return Err(bad("invalid partial v2 roots"));
    }
    if partial.sha256.len() != STATE_BYTES {
        return Err(bad("invalid partial SHA-256 state"));
    }
    Ok(partial)
}

fn read_progress(lane: &Lane, job: &Job, plen: u64, proofs: bool) -> Result<Progress, Discard> {
    let un = |m: String| Discard::Unusable(m);
    let path = lane.files_path();
    let bytes = std::fs::read(&path).map_err(|e| un(format!("{}: {e}", path.display())))?;
    let saved: Value = serde_json::from_slice(&bytes).map_err(|e| un(e.to_string()))?;
    let done = saved.get("files").ok_or_else(|| un("'files'".into()))?;
    let key = saved.get("job").ok_or_else(|| un("'job'".into()))?;
    let expected = job_key(job, plen, proofs);
    if let Some(k) = key.as_array().filter(|k| k.len() == 4) {
        let old = k[0].is_string() && k[1].is_string() && k[2].is_i64() && k[3].is_boolean();
        if old && done.is_array() {
            return Err(Discard::Quiet(
                "    Discarded the older file-only checkpoint; progress will be saved in the new format.",
            ));
        }
    }
    let Some(k) = key.as_array().filter(|k| k.len() == 5) else {
        return Err(un("checkpoint version cannot be validated".into()));
    };
    if (&k[0], &k[1], &k[4]) != (&expected[0], &expected[1], &expected[4]) {
        return Err(Discard::Quiet(
            "    Discarded progress for a different model, revision or file list.",
        ));
    }
    let Some(done) = done.as_array().filter(|_| *key == expected) else {
        return Err(un(
            "checkpoint uses a different piece length or proof configuration".into(),
        ));
    };
    let entries = expected[4].as_array().cloned().unwrap_or_default();
    let mismatch = done.len() > entries.len()
        || done
            .iter()
            .zip(&entries)
            .any(|(f, e)| f["path"] != e[0] || f["size"] != e[1]);
    if mismatch {
        return Err(un("saved files do not match the job".into()));
    }
    let done: Vec<DoneFile> = done
        .iter()
        .map(|f| DoneFile::from_json(f, plen))
        .collect::<Result<_, _>>()
        .map_err(un)?;
    let partial = match saved.get("partial") {
        None | Some(Value::Null) => None,
        Some(p) => {
            let Some(entry) = entries.get(done.len()) else {
                return Err(un("invalid partial-file checkpoint".into()));
            };
            Some(parse_partial(p, entry, plen)?)
        }
    };
    let blocks_needed = done
        .iter()
        .map(|f| ceil_blocks(f.size))
        .chain(partial.as_ref().map(|p| p.offset / BLOCK as u64))
        .try_fold(0u64, u64::checked_add)
        .and_then(|n| n.checked_mul(32))
        .ok_or_else(|| un("checkpoint block count overflow".into()))?;
    if proofs && blocks_needed > 0 {
        let blocks = lane.blocks_path();
        let have = std::fs::metadata(&blocks)
            .map_err(|e| un(format!("{}: {e}", blocks.display())))?
            .len();
        if have < blocks_needed {
            return Err(un("saved block hashes are incomplete".into()));
        }
    }
    Ok(Progress { done, partial })
}

/// Completed files and the partial file of an earlier run of this job; anything that does not check
/// out is thrown away (with a line saying so) and the job rebuilds from scratch.
pub fn load_progress(lane: &Lane, job: &Job, plen: u64, proofs: bool) -> Progress {
    if !lane.files_path().exists() {
        return Progress::default();
    }
    match read_progress(lane, job, plen, proofs) {
        Ok(p) => p,
        Err(Discard::Quiet(line)) => {
            let _ = clear_files(lane);
            println!("{line}");
            Progress::default()
        }
        Err(Discard::Unusable(why)) => {
            let _ = clear_files(lane);
            println!("    Discarded unusable file checkpoint ({why}); rebuilding from scratch.");
            Progress::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_text_matches_pythons_json() {
        // json.dumps("a/<e-acute>\"\n<emoji>"), ensure_ascii on.
        assert_eq!(
            py_json_str("a/\u{e9}\"\n\u{1f600}"),
            "\"a/\\u00e9\\\"\\n\\ud83d\\ude00\""
        );
        let p = Partial {
            path: "m.bin".into(),
            offset: 262144,
            v1: vec![1; 20],
            roots: vec![2; 32],
            sha256: vec![3; 40],
        };
        // hashlib.sha256(json.dumps(["m.bin",262144,"01"*20,"02"*32,"03"*40],separators=(",",":")).encode())
        assert_eq!(partial_checksum(&p), PY_CHECKSUM);
    }

    const PY_CHECKSUM: &str = "40783150c81e8b08762eaa785f8306839ec41a5c2fef424f351c30d2025f9d6c";
}
