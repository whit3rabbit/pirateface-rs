#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use super::*;
use crate::bencode::{Value, encode};
use crate::config::Config;
use crate::torrent::Magnet;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn downloader(hf_first: bool) -> Downloader {
    let mut c = Config::from_env().unwrap();
    (c.use_swarm, c.hf_first) = (true, hf_first);
    Downloader::new(c).unwrap()
}

/// The sources one listed file is tried from, with the site counting `seeders`.
fn order(dl: &Downloader, source: PlanSource, seeders: Option<i64>) -> Vec<Source> {
    let info = Value::dict([
        ("length", Value::Int(4)),
        ("name", Value::str("w.bin")),
        ("piece length", Value::Int(16384)),
        ("pieces", Value::bytes(vec![0u8; 20])),
    ]);
    let meta = TorrentMeta::parse(&encode(&Value::dict([("info", info)]))).unwrap();
    let file = PlannedFile {
        path: "w.bin".into(),
        size: Some(4),
        fingerprint: Some(Fingerprint::Sha256("a".repeat(64))),
    };
    let plan = Plan {
        repo: "org/model".into(),
        revision: "main".into(),
        commit: COMMIT.into(),
        files: vec![file.clone()],
        source,
        private: false,
        listing: None,
    };
    let ctx = SwarmContext {
        repo: plan.repo.clone(),
        magnet: Magnet::parse(&format!("magnet:?xt=urn:btih:{}", meta.info_hash_v1)).unwrap(),
        meta,
        shas: None,
        revision: Some(COMMIT.into()),
        web_seeds: Vec::new(),
        seeders,
    };
    let tf = ctx.file_for(&file, COMMIT);
    assert!(tf.is_some());
    dl.order(&plan, &file, Some(&ctx), tf)
}

#[test]
fn an_unseeded_repo_goes_straight_to_hugging_face() {
    use Source::{HuggingFace, Swarm};
    let dl = downloader(false);
    let hf = PlanSource::HuggingFace;
    assert_eq!(order(&dl, hf, Some(0)), [HuggingFace]);
    // Seeded, or not counted: the swarm is worth the try.
    assert_eq!(order(&dl, hf, Some(1)), [Swarm, HuggingFace]);
    assert_eq!(order(&dl, hf, None), [Swarm, HuggingFace]);
}

#[test]
fn an_unseeded_swarm_is_kept_when_it_is_the_last_resort() {
    use Source::{HuggingFace, Swarm};
    let dl = downloader(false);
    for source in [PlanSource::PirateFaceOnly, PlanSource::ListingStandIn] {
        assert_eq!(order(&dl, source, Some(0)), [Swarm], "{source:?}");
    }
    // Hugging Face first: the swarm is asked only once Hugging Face failed.
    let dl = downloader(true);
    assert_eq!(
        order(&dl, PlanSource::HuggingFace, Some(0)),
        [HuggingFace, Swarm]
    );
}
