//! The info dict and .torrent from per-file hashes: file list with BEP 47 pads, BEP 52 file tree,
//! piece layers, and both infohashes.

use std::collections::BTreeMap;

use sha1::Sha1;
use sha2::{Digest, Sha256};

use super::{Built, FileHashed, Source};
use crate::bencode::{Value, encode};

pub(super) fn assemble(
    name: &str,
    sources: &[Source],
    hashed: &[FileHashed],
    trackers: &[String],
    plen: u64,
) -> Built {
    let paths: Vec<Vec<String>> = sources.iter().map(|s| s.path.clone()).collect();
    assemble_paths(name, &paths, hashed, trackers, plen)
}

/// `assemble` from path components alone: pf work hashes streams itself and has no `Source`s.
pub(super) fn assemble_paths(
    name: &str,
    sources: &[Vec<String>],
    hashed: &[FileHashed],
    trackers: &[String],
    plen: u64,
) -> Built {
    let padded = sources.len() > 1;
    let (mut files, mut tree, mut layers, mut pieces, mut sums) = (
        Vec::new(),
        BTreeMap::new(),
        BTreeMap::new(),
        Vec::new(),
        BTreeMap::new(),
    );
    let mut pad_index = 0;
    for (s, h) in sources.iter().zip(hashed) {
        pieces.extend_from_slice(&h.v1_pieces);
        if let Some(sum) = &h.sha256 {
            sums.insert(s.join("/"), sum.clone());
        }
        let mut entry = BTreeMap::from([(b"length".to_vec(), Value::Int(h.size as i64))]);
        if let Some(root) = h.root {
            entry.insert(b"pieces root".to_vec(), Value::bytes(root.to_vec()));
            if !h.layer.is_empty() {
                layers.insert(root.to_vec(), Value::bytes(h.layer.clone()));
            }
        }
        insert_tree(&mut tree, s, Value::Dict(entry));
        let path = Value::List(s.iter().map(|c| Value::str(c)).collect());
        files.push(Value::dict([
            ("length", Value::Int(h.size as i64)),
            ("path", path),
        ]));
        let pad = (plen - h.size % plen) % plen;
        if pad > 0 && padded {
            pad_index += 1;
            let p = Value::List(vec![
                Value::str(".pad"),
                Value::str(&format!("{pad_index}-{pad}")),
            ]);
            files.push(Value::dict([
                ("attr", Value::str("p")),
                ("length", Value::Int(pad as i64)),
                ("path", p),
            ]));
        }
    }
    let info = Value::dict([
        ("file tree", Value::Dict(tree)),
        ("files", Value::List(files)),
        ("meta version", Value::Int(2)),
        ("name", Value::str(name)),
        ("piece length", Value::Int(plen as i64)),
        ("pieces", Value::Bytes(pieces)),
    ]);
    let info_bytes = encode(&info);
    let announce_list = Value::List(
        trackers
            .iter()
            .map(|t| Value::List(vec![Value::str(t)]))
            .collect(),
    );
    let torrent = encode(&Value::dict([
        ("announce", Value::str(&trackers[0])),
        ("announce-list", announce_list),
        ("info", info),
        ("piece layers", Value::Dict(layers)),
    ]));
    Built {
        v1: hex::encode(Sha1::digest(&info_bytes)),
        v2: hex::encode(Sha256::digest(&info_bytes)),
        info: info_bytes,
        torrent,
        sums,
        blocks: None,
    }
}

fn insert_tree(tree: &mut BTreeMap<Vec<u8>, Value>, path: &[String], entry: Value) {
    let mut node = tree;
    for part in path {
        let child = node
            .entry(part.as_bytes().to_vec())
            .or_insert_with(|| Value::Dict(BTreeMap::new()));
        let Value::Dict(d) = child else {
            unreachable!("tree nodes are dicts")
        };
        node = d;
    }
    node.insert(Vec::new(), entry);
}
