//! The live engine's pure parts: which open torrent a plan hash names, and where a torrent writes.

use super::{HeldFile, LiveEngine, TorrentMeta, open_key};

#[test]
fn a_torrent_opened_under_its_v2_is_found_by_its_v1() {
    let open = [("v2hash", "v1hash", Some("v2hash"))];
    assert_eq!(
        open_key(open.into_iter(), "v1hash").as_deref(),
        Some("v2hash")
    );
    assert_eq!(
        open_key(open.into_iter(), "V1HASH").as_deref(),
        Some("v2hash")
    );
    assert_eq!(open_key(open.into_iter(), "other"), None);
}

fn meta(v1: &str) -> TorrentMeta {
    TorrentMeta {
        name: "Qwen4-35B-A3B-GGUF".into(),
        files: Vec::new(),
        single: false,
        piece_length: 1 << 24,
        total_entries: 0,
        info_hash_v1: v1.into(),
        info_hash_v2: None,
        url_list: Vec::new(),
        trackers: Vec::new(),
        info_bytes: Vec::new(),
    }
}

fn held(infohash: &str, torrent_name: &str) -> HeldFile {
    HeldFile {
        path: "a.gguf".into(),
        file_root: String::new(),
        infohash: infohash.into(),
        repo_id: "o/Qwen4-35B-A3B-GGUF".into(),
        torrent_name: torrent_name.into(),
        size_bytes: 1,
        partial: false,
    }
}

#[test]
fn listings_of_one_name_get_folders_of_their_own() {
    let (a, b) = ("a".repeat(40), "b".repeat(40));
    let (fa, fb) = (
        LiveEngine::folder(&meta(&a), &a, &[]),
        LiveEngine::folder(&meta(&b), &b, &[]),
    );
    assert_eq!(fa, format!("{a}/Qwen4-35B-A3B-GGUF"));
    assert_ne!(fa, fb);
    // Each is one safe relative path for the store.
    assert!(crate::util::paths::unsafe_here(&fa).is_none());
}

#[test]
fn held_files_stay_where_an_older_manifest_put_them() {
    let a = "a".repeat(40);
    let old = [held(&a, "Qwen4-35B-A3B-GGUF")];
    assert_eq!(
        LiveEngine::folder(&meta(&a), &a, &old),
        "Qwen4-35B-A3B-GGUF"
    );
    // Another torrent's entries do not decide this one's folder.
    let other = [held("c", "Qwen4-35B-A3B-GGUF")];
    assert_eq!(
        LiveEngine::folder(&meta(&a), &a, &other),
        format!("{a}/Qwen4-35B-A3B-GGUF")
    );
}
