//! A .torrent's file list, read and refused the same way the Python client does (`client/files.py`):
//! every listed path becomes a path on disk, so a listing this client can't write safely is refused
//! before any piece is requested.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::bencode::{self, Limits, Value};
use crate::config::MAX_TORRENT_BYTES;
use crate::error::{Error, Result};
use crate::util::paths::{listing_problems, unsafe_here};
use crate::util::text::printable;

/// Pad bytes a creator wrote out by hand, without attr=p to say so.
const PAD_DIR: &str = ".pad";

/// Characters Python's urllib.parse.quote leaves alone (it keeps "/" and "_.-~").
const QUOTE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'_')
    .remove(b'.')
    .remove(b'-')
    .remove(b'~');

pub fn quote_path(path: &str) -> String {
    utf8_percent_encode(path, QUOTE).to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentFile {
    /// Path inside the torrent's folder, "/"-separated (the torrent name is not included).
    pub path: String,
    pub size: u64,
    /// Index in the torrent's own file list, pad files included (what BitTorrent engines number).
    pub index: usize,
    /// Byte offset of this file in the concatenated v1 stream.
    pub offset: u64,
}

#[derive(Debug, Clone)]
pub struct TorrentMeta {
    pub name: String,
    /// Real files only; BEP 47 pad files are left out.
    pub files: Vec<TorrentFile>,
    /// True when the info dict has a single `length` (the file is the torrent name itself).
    pub single: bool,
    pub piece_length: u64,
    pub total_entries: usize,
    pub info_hash_v1: String,
    /// Present for hybrid (meta version 2) torrents.
    pub info_hash_v2: Option<String>,
    /// BEP 19 web seeds from the outer dict.
    pub url_list: Vec<String>,
    pub trackers: Vec<String>,
    /// The exact bencoded info dict.
    pub info_bytes: Vec<u8>,
}

fn utf8(bytes: &[u8], what: &str) -> Result<String> {
    String::from_utf8(bytes.to_vec()).map_err(|_| Error::Unsafe(format!("{what} is not UTF-8")))
}

impl TorrentMeta {
    /// Parse a whole .torrent (bounded to `MAX_TORRENT_BYTES`), refusing unsafe listings.
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() > MAX_TORRENT_BYTES {
            return Err(Error::Unreadable(format!(
                "the .torrent is over {MAX_TORRENT_BYTES} bytes"
            )));
        }
        let bad = |e: bencode::DecodeError| Error::Unreadable(format!("not a .torrent: {e}"));
        let span = bencode::info_span(data, Limits::default()).map_err(bad)?;
        let span = span.ok_or_else(|| Error::Unreadable("the .torrent has no info dict".into()))?;
        let mut outer = bencode::decode(data, Limits::default()).map_err(bad)?;
        let url_list = match outer.get("url-list") {
            Some(Value::Bytes(b)) => vec![utf8(b, "url-list")?],
            Some(Value::List(l)) => l
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        };
        let mut trackers: Vec<String> = outer
            .get("announce")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .into_iter()
            .collect();
        for tier in outer
            .get("announce-list")
            .and_then(Value::as_list)
            .unwrap_or_default()
        {
            for t in tier
                .as_list()
                .unwrap_or_default()
                .iter()
                .filter_map(Value::as_str)
            {
                if !trackers.iter().any(|x| x == t) {
                    trackers.push(t.to_owned());
                }
            }
        }
        let info = match &mut outer {
            Value::Dict(d) => d.remove(b"info".as_slice()),
            _ => None,
        }
        .ok_or_else(|| Error::Unreadable("the .torrent has no info dict".into()))?;
        // Free outer metadata before building TorrentMeta so peak heap never holds two trees.
        drop(outer);
        let mut meta = Self::from_info_value(&info, &data[span])?;
        meta.url_list = url_list;
        meta.trackers = trackers;
        Ok(meta)
    }

    /// Parse a bare bencoded info dict (what a peer sends for a magnet).
    pub fn from_info(info_bytes: &[u8]) -> Result<Self> {
        if info_bytes.len() > MAX_TORRENT_BYTES {
            return Err(Error::Unreadable(format!(
                "the info dict is over {MAX_TORRENT_BYTES} bytes"
            )));
        }
        let info = bencode::decode(info_bytes, Limits::default())
            .map_err(|e| Error::Unreadable(format!("bad info dict: {e}")))?;
        Self::from_info_value(&info, info_bytes)
    }

    fn from_info_value(info: &Value, info_bytes: &[u8]) -> Result<Self> {
        let name_raw = info
            .get("name")
            .and_then(Value::as_bytes)
            .ok_or_else(|| Error::Unsafe("the torrent has no name".into()))?;
        if name_raw.len() > 4096 {
            return Err(Error::Unsafe("the torrent's name is too long".into()));
        }
        let name = utf8(name_raw, "the torrent's name")?;
        let name_shown = printable(&name).into_owned();
        if name.contains('/') {
            return Err(Error::Unsafe(format!(
                "{name_shown}: refusing {}: leaves its folder",
                printable(&name)
            )));
        }
        let piece_length = info
            .get("piece length")
            .and_then(Value::as_int)
            .filter(|n| *n > 0)
            .ok_or_else(|| Error::Unreadable(format!("{name_shown}: no piece length")))?
            as u64;
        let mut files = Vec::new();
        let mut offset = 0u64;
        let mut total_entries = 0usize;
        let mut symlinks = Vec::new();
        let single = info.get("files").is_none();
        if single {
            if info
                .get("attr")
                .and_then(Value::as_bytes)
                .is_some_and(|a| a.contains(&b'l'))
            {
                symlinks.push(format!("{name_shown}: a symlink"));
            }
            let len = info.get("length").and_then(Value::as_int).ok_or_else(|| {
                Error::Unsafe(format!(
                    "{name_shown}: the torrent has no file list this client can read"
                ))
            })?;
            files.push(TorrentFile {
                path: name.clone(),
                size: nonneg(len, &name_shown)?,
                index: 0,
                offset: 0,
            });
            total_entries = 1;
        } else {
            let list = info
                .get("files")
                .and_then(Value::as_list)
                .ok_or_else(|| Error::Unreadable(format!("{name_shown}: bad file list")))?;
            for (index, f) in list.iter().enumerate() {
                total_entries += 1;
                let size = nonneg(
                    f.get("length").and_then(Value::as_int).unwrap_or(-1),
                    &name_shown,
                )?;
                let attr = f.get("attr").and_then(Value::as_bytes).unwrap_or_default();
                let parts = f.get("path").and_then(Value::as_list).unwrap_or_default();
                let start = offset;
                // Lengths are attacker-chosen up to i64::MAX each: a wrapped offset would map pieces to
                // the wrong files.
                offset = offset.checked_add(size).ok_or_else(|| {
                    Error::Unsafe(format!(
                        "{name_shown}: file sizes add up past what fits in 64 bits"
                    ))
                })?;
                let parts: Vec<String> = parts
                    .iter()
                    .map(|p| {
                        let b = p.as_bytes().ok_or_else(|| {
                            Error::Unsafe(format!("{name_shown}: a path part is not a string"))
                        })?;
                        let s = utf8(b, &format!("{name_shown}: a path"))?;
                        if s.contains('/') {
                            return Err(Error::Unsafe(format!(
                                "{name_shown}: refusing {}: leaves its folder",
                                printable(&s)
                            )));
                        }
                        Ok(s)
                    })
                    .collect::<Result<_>>()?;
                if parts.is_empty() {
                    return Err(Error::Unsafe(format!(
                        "{name_shown}: a file in the torrent has no path"
                    )));
                }
                let path = parts.join("/");
                if let Some(why) = unsafe_here(&path) {
                    return Err(Error::Unsafe(format!("{name_shown}: refusing {why}")));
                }
                if attr.contains(&b'l') {
                    symlinks.push(format!("{}: a symlink", printable(&path)));
                }
                if attr.contains(&b'p') || parts[0] == PAD_DIR {
                    continue;
                }
                files.push(TorrentFile {
                    path,
                    size,
                    index,
                    offset: start,
                });
            }
        }
        let why = unsafe_here(&name)
            .or_else(|| {
                listing_problems(files.iter().map(|f| f.path.as_str()))
                    .into_iter()
                    .next()
            })
            .or_else(|| symlinks.into_iter().next());
        if let Some(why) = why {
            return Err(Error::Unsafe(format!("{name_shown}: refusing {why}")));
        }
        let v2 = info.get("meta version").and_then(Value::as_int) == Some(2);
        if v2 || info.get("file tree").is_some() {
            let tree = info.get("file tree").ok_or_else(|| {
                Error::Unsafe(format!("{name_shown}: v2 torrent has no file tree"))
            })?;
            super::v2::validate_file_tree(tree, &name_shown)?;
        }
        Ok(TorrentMeta {
            name,
            files,
            single,
            piece_length,
            total_entries,
            info_hash_v1: hex::encode(Sha1::digest(info_bytes)),
            info_hash_v2: v2.then(|| hex::encode(Sha256::digest(info_bytes))),
            url_list: Vec::new(),
            trackers: Vec::new(),
            info_bytes: info_bytes.to_vec(),
        })
    }

    pub fn file(&self, path: &str) -> Option<&TorrentFile> {
        self.files.iter().find(|f| f.path == path)
    }

    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    /// BEP 19: a base ending in "/" gets name/path appended; otherwise the URL is the file itself.
    pub fn web_seed_url(base: &str, meta: &TorrentMeta, file: &TorrentFile) -> String {
        if !base.ends_with('/') {
            return base.to_owned();
        }
        let rel = if meta.single {
            meta.name.clone()
        } else {
            format!("{}/{}", meta.name, file.path)
        };
        format!("{base}{}", quote_path(&rel))
    }

    /// The .torrent holding only the info dict (no trackers), as `--save-torrent` writes it.
    pub fn info_only_torrent(&self) -> Vec<u8> {
        let mut out = b"d4:info".to_vec();
        out.extend_from_slice(&self.info_bytes);
        out.push(b'e');
        out
    }
}

fn nonneg(n: i64, name: &str) -> Result<u64> {
    u64::try_from(n).map_err(|_| Error::Unreadable(format!("{name}: a file has no valid length")))
}
