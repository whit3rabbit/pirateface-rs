//! Origin lookup for `pf origin`: the live trust API or an offline trust-index.jsonl.gz.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Cursor, Read};
use std::path::Path;

use flate2::read::MultiGzDecoder;

use super::json::Json;
use super::probe::Sha256Probe;
use super::pyfmt::{bytes_repr, os_error};
use crate::api::{MAX_HASHES_PER_CALL, SiteClient};
use crate::error::{Error, Result};
use crate::util::patterns::is_hex;

/// The longest trust-index line read; real rows are a few hundred bytes.
const MAX_LINE: u64 = 4 << 20;
/// Cap total decompressed bytes read from a single trust-index.jsonl.gz (1 GiB).
const MAX_INDEX_BYTES: u64 = 1 << 30;
/// Cap total retained rows in memory from an offline trust index.
const MAX_ROWS: usize = 100_000;

struct LimitedReader<R> {
    inner: R,
    remaining: u64,
}

impl<R: Read> Read for LimitedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let cap = buf
            .len()
            .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        if cap == 0 {
            let mut one = [0u8; 1];
            if self.inner.read(&mut one)? > 0 {
                return Err(std::io::Error::other(
                    "trust index exceeds decompressed size limit",
                ));
            }
            return Ok(0);
        }
        let n = self.inner.read(&mut buf[..cap])?;
        self.remaining -= n as u64;
        Ok(n)
    }
}

/// Drop the rest of an over-long line without buffering it.
fn skip_line(r: &mut impl BufRead) -> std::io::Result<()> {
    loop {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            return Ok(());
        }
        match buf.iter().position(|&b| b == b'\n') {
            Some(p) => {
                r.consume(p + 1);
                return Ok(());
            }
            None => {
                let n = buf.len();
                r.consume(n);
            }
        }
    }
}

/// sha256 -> rows, from a trust-index.jsonl.gz. Only digests in `wanted` are kept (the index can be far
/// larger than the files asked about). Unparsable lines are reported through `note` and skipped; lines
/// that are not objects or carry no valid sha256 are skipped silently, as the Python client does.
/// An unreadable file is `Unreadable`, worded as Python's gzip module words it.
pub fn load_index(
    path: &Path,
    wanted: &HashSet<String>,
    note: &mut dyn FnMut(String),
) -> Result<HashMap<String, Vec<Json>>> {
    let unreadable = |e: std::io::Error| Error::Unreadable(os_error(&e, path));
    let mut file = File::open(path).map_err(unreadable)?;
    let mut rows: HashMap<String, Vec<Json>> = HashMap::new();
    // Python's gzip reads an empty file as no lines, and names the first two bytes of a non-gzip file.
    let mut magic = Vec::with_capacity(2);
    (&mut file)
        .take(2)
        .read_to_end(&mut magic)
        .map_err(unreadable)?;
    if magic.is_empty() {
        return Ok(rows);
    }
    if magic != [0x1f, 0x8b] {
        return Err(Error::Unreadable(format!(
            "Not a gzipped file ({})",
            bytes_repr(&magic)
        )));
    }
    let mut reader = BufReader::new(LimitedReader {
        inner: MultiGzDecoder::new(Cursor::new(magic).chain(file)),
        remaining: MAX_INDEX_BYTES,
    });
    let mut buf = Vec::new();
    let mut kept = 0usize;
    for i in 0u64.. {
        buf.clear();
        // Bounded: a crafted gzip can inflate to one endless line. Python reads it whole.
        let read = (&mut reader)
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut buf)
            .map_err(|e| Error::Unreadable(e.to_string()))?;
        if read == 0 {
            break;
        }
        if buf.len() as u64 > MAX_LINE {
            skip_line(&mut reader).map_err(|e| Error::Unreadable(e.to_string()))?;
            note(format!(
                "warning: {} line {}: longer than {} MiB, skipped",
                path.display(),
                i + 1,
                MAX_LINE >> 20
            ));
            continue;
        }
        let line = std::str::from_utf8(&buf)
            .map_err(|_| Error::Unreadable("stream did not contain valid UTF-8".into()))?;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // Most rows are for other files: read only their sha256, and build the full row for a match.
        let probe: Sha256Probe = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                note(format!("warning: {} line {}: {e}", path.display(), i + 1));
                continue;
            }
        };
        let Some(digest) = probe.0 else {
            continue;
        };
        if !is_hex(&digest, 64) {
            continue;
        }
        let digest = digest.to_ascii_lowercase();
        if wanted.contains(&digest) {
            if kept >= MAX_ROWS {
                return Err(Error::Unreadable(
                    "trust index matched more than maximum allowed rows".into(),
                ));
            }
            // The probe accepted this line, and it refuses exactly what `Json` refuses.
            let obj: Json =
                serde_json::from_str(line).map_err(|e| Error::Unreadable(e.to_string()))?;
            kept += 1;
            rows.entry(digest).or_default().push(obj);
        }
    }
    Ok(rows)
}

/// sha256 -> rows from the site, `MAX_HASHES_PER_CALL` hashes per request. A digest the site leaves out
/// maps to no rows; a malformed answer is `Unreadable`.
pub async fn lookup_live(
    client: &SiteClient,
    hashes: &[String],
) -> Result<HashMap<String, Vec<Json>>> {
    let mut out = HashMap::new();
    for chunk in hashes.chunks(MAX_HASHES_PER_CALL) {
        let (status, body) = client.trust_by_sha256(chunk).await?;
        // Parse before the status check, as the Python client does: its error names whichever fails first.
        let answer: Json =
            serde_json::from_slice(&body).map_err(|e| Error::Unreadable(e.to_string()))?;
        if status != 200 {
            return Err(Error::Unreadable(format!(
                "the site answered HTTP {status}"
            )));
        }
        read_answer(&answer, chunk, &mut out)?;
    }
    Ok(out)
}

/// Fold one answer into `out`, tolerating omitted keys and empty results as the Python client does.
pub(crate) fn read_answer(
    answer: &Json,
    chunk: &[String],
    out: &mut HashMap<String, Vec<Json>>,
) -> Result<()> {
    let bad = |m: String| Error::Unreadable(m);
    if !answer.is_object() {
        return Err(bad("the site's answer was not a JSON object".into()));
    }
    let empty = Json::Object(Vec::new());
    let results = match answer.get("results") {
        None | Some(Json::Null) => &empty,
        Some(r @ Json::Object(_)) => r,
        Some(_) => return Err(bad("the site's answer had a malformed results map".into())),
    };
    for digest in chunk {
        // `results.get(d) or results.get(d.lower()) or []`: a falsy value falls through.
        let value = results
            .get(digest)
            .filter(|v| v.truthy())
            .or_else(|| results.get(&digest.to_lowercase()).filter(|v| v.truthy()));
        let rows = match value {
            None => Vec::new(),
            Some(Json::Array(rows)) => rows.iter().filter(|r| r.is_object()).cloned().collect(),
            Some(_) => {
                return Err(bad(format!("the site's answer was malformed for {digest}")));
            }
        };
        out.insert(digest.clone(), rows);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Json {
        serde_json::from_str(s).expect("json")
    }

    #[test]
    fn answer_shapes() {
        let chunk = vec!["ab".to_string(), "cd".to_string()];
        let mut out = HashMap::new();
        read_answer(
            &parse(r#"{"results":{"ab":[{"source":"hf"},5],"cd":0}}"#),
            &chunk,
            &mut out,
        )
        .expect("ok");
        assert_eq!(out["ab"].len(), 1);
        assert!(out["cd"].is_empty());
        read_answer(&parse(r#"{}"#), &chunk, &mut out).expect("missing results is empty");
        read_answer(&parse(r#"{"results":null}"#), &chunk, &mut out).expect("null is empty");
        assert!(read_answer(&parse("[]"), &chunk, &mut out).is_err());
        assert!(read_answer(&parse(r#"{"results":[]}"#), &chunk, &mut out).is_err());
        let e = read_answer(&parse(r#"{"results":{"cd":"x"}}"#), &chunk, &mut out);
        assert_eq!(
            e.expect_err("malformed").to_string(),
            "the site's answer was malformed for cd"
        );
    }
}
