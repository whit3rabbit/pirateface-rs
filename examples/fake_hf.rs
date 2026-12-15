//! A local stand-in for Hugging Face for timing downloads: `pf download` and the Python client (or
//! `huggingface_hub`) fetch the same repo from it. Offline: binds 127.0.0.1 only.
//!
//! It serves one repo, `bench/model` at a fixed commit: the model info call, and HEAD and GET (with
//! Range) on `/bench/model/resolve/<rev>/<file>`. Every response waits `--rtt-ms` first, and each
//! connection is paced to `--conn-mbps` decimal MB/s, the way a CDN caps one flow. Keep-alive is kept.
//!
//!     cargo run --release --example fake_hf -- --small 200 --small-kib 256 --big-mib 0 \
//!         --rtt-ms 20 --conn-mbps 40 --port 8765
//!
//! Prints `ready http://127.0.0.1:<port>` once it is listening. With `FAKE_HF_LOG` set, logs each
//! request's method and path on stderr.

#![allow(clippy::unwrap_used)] // a bench tool: a panic is the error report

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const CHUNK: usize = 64 * 1024;

struct Opts {
    small: usize,
    small_kib: usize,
    big_mib: usize,
    rtt: Duration,
    /// Bytes per second per connection; 0 = unpaced.
    rate: f64,
    port: u16,
}

fn opts() -> Opts {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let get = |name: &str, default: f64| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .map(|v| v.parse::<f64>().unwrap())
            .unwrap_or(default)
    };
    Opts {
        small: get("--small", 100.0) as usize,
        small_kib: get("--small-kib", 256.0) as usize,
        big_mib: get("--big-mib", 0.0) as usize,
        rtt: Duration::from_secs_f64(get("--rtt-ms", 0.0) / 1000.0),
        rate: get("--conn-mbps", 0.0) * 1e6,
        port: get("--port", 0.0) as u16,
    }
}

struct Blob {
    body: Vec<u8>,
    sha256: String,
}

fn content(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(len);
    out
}

fn repo(o: &Opts) -> HashMap<String, Blob> {
    let mut files = HashMap::new();
    let mut add = |name: String, len: usize, seed: u64| {
        let body = content(len, seed);
        let sha256 = hex::encode(Sha256::digest(&body));
        files.insert(name, Blob { body, sha256 });
    };
    for i in 0..o.small {
        add(
            format!("small/f{i:04}.bin"),
            o.small_kib * 1024,
            i as u64 + 1,
        );
    }
    if o.big_mib > 0 {
        add("big.bin".into(), o.big_mib << 20, 999);
    }
    files
}

/// The `/tree` listing `huggingface_hub` 2.x pages through (one page here).
fn tree(files: &HashMap<String, Blob>) -> String {
    let mut names: Vec<&String> = files.keys().collect();
    names.sort();
    let entries: Vec<_> = names
        .iter()
        .map(|n| {
            let b = &files[*n];
            serde_json::json!({"type": "file", "path": n, "size": b.body.len(), "oid": &b.sha256[..40],
                "lfs": {"oid": b.sha256, "size": b.body.len(), "pointerSize": 134}})
        })
        .collect();
    serde_json::Value::Array(entries).to_string()
}

fn info(files: &HashMap<String, Blob>) -> String {
    let mut names: Vec<&String> = files.keys().collect();
    names.sort();
    let siblings: Vec<_> = names
        .iter()
        .map(|n| {
            let b = &files[*n];
            serde_json::json!({"rfilename": n, "size": b.body.len(),
                "lfs": {"sha256": b.sha256, "size": b.body.len(), "pointerSize": 134}})
        })
        .collect();
    serde_json::json!({"id": "bench/model", "sha": COMMIT, "private": false, "gated": false,
        "siblings": siblings})
    .to_string()
}

#[tokio::main]
async fn main() {
    let o = opts();
    let files = Arc::new(repo(&o));
    let info = Arc::new((info(&files), tree(&files)));
    let listener = TcpListener::bind(("127.0.0.1", o.port)).await.unwrap();
    println!("ready http://{}", listener.local_addr().unwrap());
    let (rtt, rate) = (o.rtt, o.rate);
    loop {
        let (sock, _) = listener.accept().await.unwrap();
        let (files, info) = (files.clone(), info.clone());
        tokio::spawn(async move {
            let _ = conn(sock, &files, &info.0, &info.1, rtt, rate).await;
        });
    }
}

/// One keep-alive connection: requests in turn until the peer closes.
async fn conn(
    mut sock: TcpStream,
    files: &HashMap<String, Blob>,
    info: &str,
    tree: &str,
    rtt: Duration,
    rate: f64,
) -> std::io::Result<()> {
    sock.set_nodelay(true)?;
    let mut buf = Vec::new();
    let mut pace = (Instant::now(), 0u64);
    loop {
        let head = loop {
            if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                buf.drain(..end + 4);
                break head;
            }
            let mut tmp = [0u8; 8192];
            let n = sock.read(&mut tmp).await?;
            if n == 0 {
                return Ok(());
            }
            buf.extend_from_slice(&tmp[..n]);
        };
        let mut lines = head.lines();
        let mut first = lines.next().unwrap_or("").split(' ');
        let (method, target) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
        let headers: HashMap<String, String> = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
            .collect();
        let path = target.split('?').next().unwrap_or("");
        if std::env::var_os("FAKE_HF_LOG").is_some() {
            eprintln!("{method} {path}");
        }
        tokio::time::sleep(rtt).await;
        let prefix = "/bench/model/resolve/";
        let json = "Content-Type: application/json\r\n";
        let (status, extra, body): (&str, String, &[u8]) = if path
            .starts_with("/api/models/bench/model/tree/")
        {
            ("200 OK", json.into(), tree.as_bytes())
        } else if path.starts_with("/api/models/bench/model") {
            ("200 OK", json.into(), info.as_bytes())
        } else if let Some(rest) = path.strip_prefix(prefix) {
            let file = rest.split_once('/').map(|(_, f)| f).unwrap_or("");
            match files.get(file) {
                None => ("404 Not Found", String::new(), b"".as_slice()),
                Some(b) => {
                    let tags = format!(
                        "X-Repo-Commit: {COMMIT}\r\nETag: \"{0}\"\r\nX-Linked-Etag: \"{0}\"\r\nX-Linked-Size: {1}\r\nAccept-Ranges: bytes\r\n",
                        b.sha256,
                        b.body.len()
                    );
                    match range(headers.get("range"), b.body.len()) {
                        Some((s, e)) => (
                            "206 Partial Content",
                            format!("{tags}Content-Range: bytes {s}-{e}/{}\r\n", b.body.len()),
                            &b.body[s..=e],
                        ),
                        None => ("200 OK", tags, &b.body[..]),
                    }
                }
            }
        } else {
            ("404 Not Found", String::new(), b"".as_slice())
        };
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{extra}\r\n",
            body.len()
        );
        sock.write_all(head.as_bytes()).await?;
        if method != "HEAD" {
            for chunk in body.chunks(CHUNK) {
                sock.write_all(chunk).await?;
                if rate > 0.0 {
                    // Pace this connection to `rate` across its whole life, as a token bucket would.
                    if pace.0.elapsed() > Duration::from_secs(1) && pace.1 == 0 {
                        pace.0 = Instant::now();
                    }
                    pace.1 += chunk.len() as u64;
                    let due = pace.0 + Duration::from_secs_f64(pace.1 as f64 / rate);
                    tokio::time::sleep_until(due.into()).await;
                }
            }
        }
        // Idle time between requests does not bank bandwidth.
        pace = (Instant::now(), 0);
        if headers
            .get("connection")
            .is_some_and(|v| v.eq_ignore_ascii_case("close"))
        {
            return Ok(());
        }
    }
}

/// `bytes=a-b`, `bytes=a-` or `bytes=-n` within `len`, inclusive.
fn range(value: Option<&String>, len: usize) -> Option<(usize, usize)> {
    let spec = value?.strip_prefix("bytes=")?;
    let (a, b) = spec.split_once('-')?;
    let (s, e) = match (a.parse::<usize>().ok(), b.parse::<usize>().ok()) {
        (Some(s), Some(e)) => (s, e.min(len - 1)),
        (Some(s), None) => (s, len - 1),
        (None, Some(n)) => (len.saturating_sub(n), len - 1),
        (None, None) => return None,
    };
    (s <= e && e < len).then_some((s, e))
}
