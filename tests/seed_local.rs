//! Seeding without a network: block proofs fold up to the .torrent's own hashes, staging keeps links
//! inside the model folder, the quant check reads the torrent's piece hashes, and trackers can change
//! without changing the infohash.
#![allow(clippy::unwrap_used)]

use std::io::Cursor;

use pirateface::bencode::{Limits, Value, decode};
use pirateface::seed::{package, proofs, quant};
use pirateface::torrent::TorrentMeta;
use pirateface::torrent::hybrid::{Options, Source, build, build_from};
use sha2::{Digest, Sha256};

const BLOCK: usize = 16 * 1024;

fn bytes(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

fn mem(name: &str, data: Vec<u8>) -> Source {
    Source {
        path: vec![name.to_owned()],
        open: Box::new(move || Ok(Box::new(Cursor::new(data.clone())))),
    }
}

fn tr() -> Vec<String> {
    vec!["udp://tracker.pirateface.co:1337/announce".into()]
}

fn fold(mut h: [u8; 32], mut index: usize, siblings: &[u8]) -> [u8; 32] {
    for s in siblings.chunks(32) {
        let mut d = Sha256::new();
        if index.is_multiple_of(2) {
            d.update(h);
            d.update(s);
        } else {
            d.update(s);
            d.update(h);
        }
        h = d.finalize().into();
        index /= 2;
    }
    h
}

fn leaf(data: &[u8], block: usize) -> [u8; 32] {
    Sha256::digest(&data[block * BLOCK..((block + 1) * BLOCK).min(data.len())]).into()
}

#[test]
fn block_proofs_fold_to_the_torrent_hashes() {
    let plen = 2 * BLOCK as u64;
    let (big, small) = (bytes(5 * BLOCK + 100, 1), bytes(3 * BLOCK, 7));
    let opts = Options {
        keep_blocks: true,
        ..Default::default()
    };
    let sources = vec![mem("big.bin", big.clone()), mem("small.bin", small.clone())];
    let mut built = build_from("m", sources, &tr(), plen, opts).unwrap();
    let torrent = decode(&built.torrent, Limits::default()).unwrap();
    let info = torrent.get("info").unwrap();
    let root = |name: &str| {
        let tree = info.get("file tree").unwrap().as_dict().unwrap();
        let leaf = tree[name.as_bytes()].as_dict().unwrap()[&b""[..]].clone();
        leaf.get("pieces root")
            .unwrap()
            .as_bytes()
            .unwrap()
            .to_vec()
    };
    let picks = vec![
        ("big.bin".to_owned(), 5),
        ("big.bin".to_owned(), 0),
        ("small.bin".to_owned(), 2),
    ];
    let blocks = built.blocks.as_mut().unwrap();
    let sib = proofs::siblings(blocks, &picks, plen).unwrap();
    // big.bin is longer than a piece: block 5 proves into piece 2 of its piece layer, block 0 into piece 0.
    let layers = torrent.get("piece layers").unwrap().as_dict().unwrap();
    let layer = layers[&root("big.bin")].as_bytes().unwrap();
    assert_eq!(fold(leaf(&big, 5), 1, &sib[..32]), layer[64..96]);
    assert_eq!(fold(leaf(&big, 0), 0, &sib[32..64]), layer[..32]);
    // small.bin is one piece or less... here 3 blocks over 2 pieces, so it also has a layer.
    let layer = layers[&root("small.bin")].as_bytes().unwrap();
    assert_eq!(fold(leaf(&small, 2), 0, &sib[64..96]), layer[32..64]);
    assert_eq!(sib.len(), 3 * 32);
    // A block the file does not have is refused, never answered with made-up hashes.
    assert!(proofs::siblings(blocks, &[("big.bin".into(), 6)], plen).is_err());
    assert!(proofs::siblings(blocks, &[("nope".into(), 0)], plen).is_err());
}

#[test]
fn a_file_within_one_piece_proves_to_its_root() {
    let plen = 16 * BLOCK as u64;
    let data = bytes(5 * BLOCK, 3);
    let opts = Options {
        keep_blocks: true,
        ..Default::default()
    };
    let mut built = build_from("m", vec![mem("f", data.clone())], &tr(), plen, opts).unwrap();
    let torrent = decode(&built.torrent, Limits::default()).unwrap();
    let info = torrent.get("info").unwrap();
    let tree = info.get("file tree").unwrap().as_dict().unwrap();
    let root = tree[&b"f"[..]].as_dict().unwrap()[&b""[..]]
        .get("pieces root")
        .unwrap()
        .as_bytes()
        .unwrap()
        .to_vec();
    let sib = proofs::siblings(built.blocks.as_mut().unwrap(), &[("f".into(), 3)], plen).unwrap();
    assert_eq!(sib.len(), 3 * 32); // 5 blocks pad to a tree 8 wide
    assert_eq!(fold(leaf(&data, 3), 3, &sib), root[..]);
}

#[cfg(unix)]
#[test]
fn staging_links_model_files_and_refuses_links_out() {
    let tmp = tempfile::tempdir().unwrap();
    let (src, dest) = (
        tmp.path().join("model"),
        tmp.path().join("seeds/files/model"),
    );
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::create_dir_all(src.join(".git")).unwrap();
    std::fs::write(src.join("config.json"), "{}").unwrap();
    std::fs::write(src.join("sub/w.safetensors"), "w").unwrap();
    std::fs::write(src.join(".git/HEAD"), "x").unwrap();
    std::fs::write(src.join("key.pem"), "secret").unwrap();
    for secret in [
        "id_ed25519",
        "id_ecdsa.pub",
        "cert.p12",
        "credentials.json",
        "sub/token",
    ] {
        std::fs::write(src.join(secret), "secret").unwrap();
    }
    std::fs::write(src.join("tokenizer.json"), "{}").unwrap();
    std::os::unix::fs::symlink(src.join("config.json"), src.join("inside.json")).unwrap();
    let (included, skipped) = package::stage(&src, &dest).unwrap();
    assert_eq!(
        included,
        [
            "config.json",
            "inside.json",
            "sub/w.safetensors",
            "tokenizer.json"
        ]
    );
    // Reported, never linked.
    assert_eq!(
        skipped,
        [
            ".git/HEAD",
            "cert.p12",
            "credentials.json",
            "id_ecdsa.pub",
            "id_ed25519",
            "key.pem",
            "sub/token"
        ]
    );
    assert!(
        std::fs::symlink_metadata(dest.join("sub/w.safetensors"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    // A link to a file outside the model folder is refused, not followed.
    std::fs::write(tmp.path().join("outside.txt"), "o").unwrap();
    std::os::unix::fs::symlink(tmp.path().join("outside.txt"), src.join("leak.txt")).unwrap();
    assert!(package::stage(&src, &dest).is_err());
    // Rerunning clears only the links it made; a real file in the seed folder stays.
    std::fs::remove_file(src.join("leak.txt")).unwrap();
    std::fs::write(dest.join("downloaded.bin"), "d").unwrap();
    package::stage(&src, &dest).unwrap();
    assert!(dest.join("downloaded.bin").is_file());
}

#[test]
fn unportable_names_are_refused() {
    let p = package::unportable(&["A/x".into(), "a/y".into(), "ok".into(), "bad/../up".into()]);
    assert!(p.iter().any(|x| x.contains("differ only in case")), "{p:?}");
    assert!(p.iter().any(|x| x.contains("leaves its folder")), "{p:?}");
    assert!(package::unportable(&["fine/name.bin".into()]).is_empty());
}

#[test]
fn trackers_change_but_the_infohash_does_not() {
    let built = build_from(
        "m",
        vec![mem("f", bytes(100, 0))],
        &["udp://a.example/announce".into()],
        16 * BLOCK as u64,
        Options::default(),
    )
    .unwrap();
    let mine = vec![
        "udp://tracker.pirateface.co:1337/announce".into(),
        "http://tracker.pirateface.co:6970/ab/announce".into(),
    ];
    let moved = package::with_trackers(&built.torrent, &mine).unwrap();
    let (a, b) = (
        TorrentMeta::parse(&built.torrent).unwrap(),
        TorrentMeta::parse(&moved).unwrap(),
    );
    assert_eq!(
        (a.info_hash_v1, a.info_hash_v2),
        (b.info_hash_v1, b.info_hash_v2)
    );
    assert_eq!(b.trackers, mine);
    let m = package::magnet("aa", Some("bb"), Some("a b~"), &mine[..1]);
    assert_eq!(
        m,
        "magnet:?xt=urn:btih:aa&xt=urn:btmh:1220bb&dn=a%20b~&tr=udp%3A%2F%2Ftracker.pirateface.co%3A1337%2Fannounce"
    );
}

#[test]
fn piece_hashes_tell_which_copy_a_folder_holds() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("m");
    std::fs::create_dir_all(&src).unwrap();
    let data = bytes(40 * BLOCK + 5, 9);
    std::fs::write(src.join("model.safetensors"), &data).unwrap();
    std::fs::write(src.join("config.json"), "{}").unwrap();
    let built = build(
        &src,
        None,
        &tr(),
        Some(16 * BLOCK as u64),
        Options::default(),
    )
    .unwrap();
    let torrent = decode(&built.torrent, Limits::default()).unwrap();
    assert_eq!(
        quant::piece_agrees(&torrent, "model.safetensors", &src),
        Some(true)
    );
    // Same size, one byte changed in the last piece: the piece layer says no.
    let mut other = data.clone();
    *other.last_mut().unwrap() ^= 1;
    std::fs::write(src.join("model.safetensors"), &other).unwrap();
    assert_eq!(
        quant::piece_agrees(&torrent, "model.safetensors", &src),
        Some(false)
    );
    // Without v2 hashes the v1 pieces (with BEP 47 pads) decide.
    let mut v1 = torrent.clone();
    if let Value::Dict(top) = &mut v1
        && let Some(Value::Dict(info)) = top.get_mut(&b"info"[..])
    {
        info.remove(&b"file tree"[..]);
    }
    assert_eq!(
        quant::piece_agrees(&v1, "model.safetensors", &src),
        Some(false)
    );
    std::fs::write(src.join("model.safetensors"), &data).unwrap();
    assert_eq!(
        quant::piece_agrees(&v1, "model.safetensors", &src),
        Some(true)
    );
    assert_eq!(
        quant::weights(&src, &["model.safetensors".into(), "config.json".into()]).len(),
        1
    );
}

#[cfg(unix)]
#[test]
fn clear_links_keeps_real_files_and_removes_every_link() {
    let tmp = tempfile::tempdir().unwrap();
    let (seed, outside) = (tmp.path().join("seed"), tmp.path().join("outside"));
    std::fs::create_dir_all(seed.join("sub")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("w.bin"), "w").unwrap();
    std::fs::write(seed.join("real.bin"), "r").unwrap();
    std::os::unix::fs::symlink(outside.join("w.bin"), seed.join("sub/w.bin")).unwrap();
    std::os::unix::fs::symlink(tmp.path().join("gone"), seed.join("dangling")).unwrap();
    std::os::unix::fs::symlink(&outside, seed.join("dir-link")).unwrap();
    package::clear_links(&seed);
    // File links, a dangling one and a folder link go (a kept folder link would let the next link()
    // write outside the seed folder); the folder they emptied goes; the targets stay.
    assert!(seed.join("real.bin").is_file());
    assert!(!seed.join("sub").exists());
    assert!(std::fs::symlink_metadata(seed.join("dangling")).is_err());
    assert!(std::fs::symlink_metadata(seed.join("dir-link")).is_err());
    assert!(outside.join("w.bin").is_file());
    // Linking through the old folder-link name now makes a real folder inside the seed folder.
    package::link(&outside.join("w.bin"), &seed.join("dir-link/w.bin")).unwrap();
    assert!(
        !std::fs::symlink_metadata(seed.join("dir-link"))
            .unwrap()
            .is_symlink()
    );
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
}
