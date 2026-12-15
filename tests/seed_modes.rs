//! The seed modes beyond one model: per-file swarms, --hf-cache planning and --from-cache matching,
//! against temp folders and mock servers. No real torrent client is contacted.
#![allow(clippy::unwrap_used)]

mod common;

use std::path::Path;

use pirateface::api::{Entry, SiteClient};
use pirateface::clients::{Client, QBittorrent};
use pirateface::prompt::Yes;
use pirateface::seed::from_cache::sources::{Blobs, Hasher, Snapshots};
use pirateface::seed::from_cache::{candidate, coverage};
use pirateface::seed::per_file::{Adder, biggest_file, local_files};
use pirateface::torrent::TorrentMeta;
use pirateface::torrent::hybrid::{Options, build};
use serde_json::json;
use sha2::{Digest, Sha256};
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

// Only the symlink-based tests use these; on Windows they would be unused, and CI denies warnings.
#[cfg(unix)]
use pirateface::{
    download::Downloader, seed::Seeder, seed::from_cache::sources::huggingface,
    seed::hf_cache::Status,
};
#[cfg(unix)]
use wiremock::matchers::method;

#[cfg(unix)]
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const MIB: usize = 1 << 20;

fn sha(d: &[u8]) -> String {
    hex::encode(Sha256::digest(d))
}

fn tr() -> Vec<String> {
    vec!["udp://tracker.pirateface.co:1337/announce".into()]
}

/// A model folder `m` under `dir` with one file over 1 MiB, built into a hybrid torrent.
fn model(dir: &Path) -> (Vec<u8>, Vec<u8>) {
    let big: Vec<u8> = (0..MIB + 5).map(|i| (i % 251) as u8).collect();
    std::fs::create_dir_all(dir.join("m")).unwrap();
    std::fs::write(dir.join("m/big.bin"), &big).unwrap();
    std::fs::write(dir.join("m/small.txt"), "s").unwrap();
    (
        build(&dir.join("m"), None, &tr(), None, Options::default())
            .unwrap()
            .torrent,
        big,
    )
}

#[test]
fn per_file_takes_whole_files_of_a_mebibyte_or_more() {
    let tmp = tempfile::tempdir().unwrap();
    let (data, _) = model(tmp.path());
    assert!(biggest_file(&data).unwrap() > MIB as u64);
    let found = local_files(&data, tmp.path()).unwrap().unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0, tmp.path().join("m/big.bin"));
    assert_eq!(found[0].1.len(), 64);
    // A file at the wrong size is not offered.
    std::fs::write(tmp.path().join("m/big.bin"), "short").unwrap();
    assert!(local_files(&data, tmp.path()).unwrap().unwrap().is_empty());
}

async fn qbt(server: &MockServer) -> Client {
    Mock::given(path("/api/v2/app/version"))
        .respond_with(ResponseTemplate::new(200).set_body_string("v5"))
        .mount(server)
        .await;
    Mock::given(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(server)
        .await;
    Mock::given(path("/api/v2/torrents/setForceStart"))
        .respond_with(ResponseTemplate::new(200))
        .mount(server)
        .await;
    Client::QBittorrent(
        QBittorrent::connect_to(server.uri(), None, "")
            .await
            .unwrap(),
    )
}

async fn site_with(root: &str, siblings: serde_json::Value) -> MockServer {
    use pirateface::bencode::{Value, encode};
    let root_bytes = hex::decode(root).unwrap();
    let leaf = Value::dict([
        ("length", Value::Int((MIB + 5) as i64)),
        ("pieces root", Value::bytes(root_bytes)),
    ]);
    let tree = Value::dict([(
        "big.bin",
        Value::Dict(std::collections::BTreeMap::from([(Vec::new(), leaf)])),
    )]);
    let info = Value::dict([
        ("file tree", tree),
        ("meta version", Value::Int(2)),
        ("name", Value::str("big.bin")),
        ("piece length", Value::Int(262_144)),
    ]);
    let info_bytes = encode(&info);
    let v2 = hex::encode(Sha256::digest(&info_bytes));
    let torrent = encode(&Value::dict([("info", info)]));
    let site = MockServer::start().await;
    Mock::given(path(format!("/api/files/{root}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "big.bin", "infohashV2": v2, "siblings": siblings,
            "torrent": "/api/torrents/perfile.torrent", "root": root})))
        .mount(&site)
        .await;
    Mock::given(path("/api/torrents/perfile.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(torrent))
        .mount(&site)
        .await;
    site
}

#[cfg(unix)]
struct BodyContains(Vec<u8>);

#[cfg(unix)]
impl wiremock::Match for BodyContains {
    fn matches(&self, req: &wiremock::Request) -> bool {
        req.body
            .windows(self.0.len())
            .any(|w| w == self.0.as_slice())
    }
}

#[cfg(unix)]
#[tokio::test]
async fn shared_files_join_their_swarm_linked_and_unchecked() {
    let tmp = tempfile::tempdir().unwrap();
    let (data, _) = model(tmp.path());
    let v1 = TorrentMeta::parse(&data).unwrap().info_hash_v1;
    let found = local_files(&data, tmp.path()).unwrap().unwrap();
    let root = found[0].1.clone();
    let site = site_with(
        &root,
        json!([{"infohash": v1}, {"infohash": "cd".repeat(20)}]),
    )
    .await;
    let server = MockServer::start().await;
    let client = qbt(&server).await;
    let seeds = tmp.path().join("seeds");
    Mock::given(path("/api/v2/torrents/add"))
        .and(BodyContains(b"name=\"skip_checking\"\r\n\r\ntrue".to_vec()))
        .and(BodyContains(
            format!("per-file/{}", &root[..16]).into_bytes(),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&server)
        .await;
    let sc = SiteClient::new(&common::config(
        &site.uri(),
        "http://127.0.0.1:9",
        tmp.path(),
    ))
    .unwrap();
    let mut adder = Adder::new(&client, &sc, seeds.clone(), None, &Yes)
        .await
        .unwrap();
    adder.add_files(&found, &v1, true, Some("org/m")).await;
    assert_eq!((adder.listed, adder.added.len()), (1, 1));
    let link = seeds.join("per-file").join(&root[..16]).join("big.bin");
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[tokio::test]
async fn a_file_only_in_this_upload_needs_no_swarm_of_its_own() {
    let tmp = tempfile::tempdir().unwrap();
    let (data, _) = model(tmp.path());
    let v1 = TorrentMeta::parse(&data).unwrap().info_hash_v1;
    let found = local_files(&data, tmp.path()).unwrap().unwrap();
    let site = site_with(&found[0].1, json!([{"infohash": v1}])).await;
    let server = MockServer::start().await;
    let client = qbt(&server).await;
    Mock::given(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let sc = SiteClient::new(&common::config(
        &site.uri(),
        "http://127.0.0.1:9",
        tmp.path(),
    ))
    .unwrap();
    let mut adder = Adder::new(&client, &sc, tmp.path().join("seeds"), None, &Yes)
        .await
        .unwrap();
    adder.add_files(&found, &v1, true, None).await;
    assert_eq!((adder.listed, adder.added.len()), (1, 0));
}

/// A Hugging Face cache snapshot whose entries link to blobs named by `blob_name(path, content)`.
#[cfg(unix)]
fn cache_repo(hub: &Path, repo: &str, files: &[(&str, &[u8], String)]) {
    let dir = hub.join(format!("models--{}", repo.replace('/', "--")));
    let snap = dir.join("snapshots").join(COMMIT);
    std::fs::create_dir_all(dir.join("blobs")).unwrap();
    std::fs::create_dir_all(&snap).unwrap();
    for (name, content, blob) in files {
        std::fs::write(dir.join("blobs").join(blob), content).unwrap();
        std::os::unix::fs::symlink(format!("../../blobs/{blob}"), snap.join(name)).unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn hf_cache_plan_submits_complete_models_and_skips_altered_ones() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = tmp.path().join("hub");
    let w = b"weights".as_slice();
    let blob_id = "1111111111111111111111111111111111111111".to_owned();
    cache_repo(
        &hub,
        "org/good",
        &[
            ("w.safetensors", w, sha(w)),
            ("config.json", b"{}", blob_id.clone()),
        ],
    );
    cache_repo(&hub, "org/bad", &[("w.safetensors", w, "f".repeat(64))]);
    let (site, hf) = (MockServer::start().await, MockServer::start().await);
    for repo in ["good", "bad"] {
        Mock::given(path(format!("/api/models/org/{repo}/revision/{COMMIT}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"sha": COMMIT, "cardData": {"license": "mit"},
                "siblings": [{"rfilename": "w.safetensors", "lfs": {"sha256": sha(w), "size": 7}},
                             {"rfilename": "config.json", "blobId": blob_id}]}),
            ))
            .mount(&hf)
            .await;
    }
    Mock::given(path("/api/licenses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"licenses": [{"id": "mit", "hfNames": ["mit"], "requiredFile": null}], "repoLicenses": []})))
        .mount(&site)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/torrents"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"error": "not listed"})))
        .mount(&site)
        .await;
    let dl = Downloader::new(common::config(&site.uri(), &hf.uri(), tmp.path())).unwrap();
    let plans = Seeder::new(&dl, &Yes).plan_cache().await.unwrap();
    let by = |r: &str| plans.iter().find(|p| p.repo == r).unwrap();
    assert_eq!(
        by("org/good").status,
        Status::Submit,
        "{:?}",
        by("org/good")
    );
    assert_eq!(by("org/bad").status, Status::Skip);
    assert!(
        by("org/bad").why.contains("differ"),
        "{}",
        by("org/bad").why
    );
}

#[test]
fn from_cache_matches_every_file_or_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (data, big) = model(tmp.path());
    let v1 = TorrentMeta::parse(&data).unwrap().info_hash_v1;
    let entry: Entry = serde_json::from_value(json!({"repoId": "org/m", "infohash": v1, "files": [
        {"path": "big.bin", "sha256": sha(&big)}, {"path": "small.txt", "sha256": sha(b"s")}]}))
    .unwrap();
    // The cache holds both files under other names: matched by content hash.
    let store = tmp.path().join("store");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join("a"), &big).unwrap();
    std::fs::write(store.join("b"), "s").unwrap();
    let mut blobs = Blobs::new();
    blobs.insert(sha(&big), store.join("a"));
    blobs.insert(sha(b"s"), store.join("b"));
    let c = candidate(
        "org/m",
        None,
        &entry,
        data.clone(),
        &blobs,
        &Snapshots::new(),
        &mut Hasher::default(),
    )
    .unwrap();
    assert_eq!(c.files["big.bin"], store.join("a"));
    // A blob of the wrong size is never linked: no candidate, and the weight shows as partial.
    std::fs::write(store.join("a"), "truncated").unwrap();
    assert!(
        candidate(
            "org/m",
            None,
            &entry,
            data,
            &blobs,
            &Snapshots::new(),
            &mut Hasher::default()
        )
        .is_none()
    );
    assert_eq!(coverage(&entry, &blobs), (1, 1));
}

#[cfg(unix)]
#[test]
fn huggingface_cache_blobs_are_keyed_by_their_own_name() {
    let tmp = tempfile::tempdir().unwrap();
    let w = b"weights".as_slice();
    cache_repo(
        tmp.path(),
        "org/m",
        &[
            ("w.safetensors", w, sha(w)),
            ("notes", b"x", "not-a-digest".into()),
        ],
    );
    let (snaps, blobs) = huggingface(tmp.path());
    assert_eq!(blobs.len(), 1);
    assert!(blobs.contains_key(&sha(w)));
    assert!(snaps["org/m"].contains_key(COMMIT));
}

#[test]
fn ollama_blobs_count_only_when_a_manifest_references_them() {
    use pirateface::seed::from_cache::sources::ollama;
    let tmp = tempfile::tempdir().unwrap();
    let (used, unused) = (b"gguf weights".as_slice(), b"stray".as_slice());
    std::fs::create_dir_all(tmp.path().join("blobs")).unwrap();
    std::fs::create_dir_all(tmp.path().join("manifests/registry/library/m")).unwrap();
    std::fs::write(
        tmp.path()
            .join("blobs")
            .join(format!("sha256-{}", sha(used))),
        used,
    )
    .unwrap();
    std::fs::write(
        tmp.path()
            .join("blobs")
            .join(format!("sha256-{}", sha(unused))),
        unused,
    )
    .unwrap();
    // A blob whose name claims one digest but holds other bytes is keyed by what it holds.
    let liar = "e".repeat(64);
    std::fs::write(
        tmp.path().join("blobs").join(format!("sha256-{liar}")),
        used,
    )
    .unwrap();
    let manifest = json!({"layers": [{"digest": format!("sha256:{}", sha(used))}, {"digest": format!("sha256:{liar}")}]});
    std::fs::write(
        tmp.path().join("manifests/registry/library/m/latest"),
        manifest.to_string(),
    )
    .unwrap();
    let blobs = ollama(tmp.path(), &mut Hasher::default());
    assert_eq!(blobs.len(), 1);
    assert!(blobs.contains_key(&sha(used)));
    assert!(!blobs.contains_key(&liar));
}
