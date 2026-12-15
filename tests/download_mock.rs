//! End-to-end downloads against mock Hugging Face and Pirate Face servers (no swarm, no network).

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

mod common;

use pirateface::Error;
use pirateface::bencode::{Value, encode};
use pirateface::download::{Downloader, Request, Source};
use sha2::{Digest, Sha256};
use wiremock::matchers::{header_exists, method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const BODY: &[u8] = b"model weights, honest bytes";

fn sha(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn info_json(sha256: &str) -> serde_json::Value {
    serde_json::json!({
        "sha": COMMIT,
        "siblings": [{"rfilename": "w.bin", "size": BODY.len(), "lfs": {"sha256": sha256, "size": BODY.len()}}]
    })
}

async fn hf_server(served: &[u8], sha256: &str) -> MockServer {
    let hf = MockServer::start().await;
    Mock::given(path_regex(r"^/api/models/org/model/revision/main$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(info_json(sha256)))
        .mount(&hf)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/org/model/resolve/{COMMIT}/w.bin")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(served.to_vec()))
        .mount(&hf)
        .await;
    hf
}

async fn site_not_listed() -> MockServer {
    let site = MockServer::start().await;
    Mock::given(path("/api/torrents"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&site)
        .await;
    site
}

#[tokio::test]
async fn hugging_face_fallback_into_hub_cache() {
    let (hf, site) = (hf_server(BODY, &sha(BODY)).await, site_not_listed().await);
    let dir = tempfile::tempdir().unwrap();
    let dl = Downloader::new(common::config(&site.uri(), &hf.uri(), dir.path())).unwrap();
    let out = dl
        .download(&Request {
            repo: "org/model".into(),
            ..Request::default()
        })
        .await
        .unwrap();
    assert_eq!(out.commit, COMMIT);
    assert_eq!(out.files[0].source, Source::HuggingFace);
    assert_eq!(std::fs::read(&out.files[0].local).unwrap(), BODY);
    let blob = dir
        .path()
        .join("hub/models--org--model/blobs")
        .join(sha(BODY));
    assert!(blob.exists());
    // Second run: served from cache, no new request needed.
    let again = dl
        .download(&Request {
            repo: "org/model".into(),
            ..Request::default()
        })
        .await
        .unwrap();
    assert_eq!(again.files[0].source, Source::Cached);
}

#[tokio::test]
async fn wrong_bytes_are_never_placed() {
    let (hf, site) = (
        hf_server(b"tampered bytes of same-ish size", &sha(BODY)).await,
        site_not_listed().await,
    );
    let dir = tempfile::tempdir().unwrap();
    let dl = Downloader::new(common::config(&site.uri(), &hf.uri(), dir.path())).unwrap();
    let err = dl
        .download(&Request {
            repo: "org/model".into(),
            ..Request::default()
        })
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::Verify { .. } | Error::Unavailable(_)),
        "{err}"
    );
    assert!(
        !dir.path()
            .join("hub/models--org--model/snapshots")
            .join(COMMIT)
            .join("w.bin")
            .exists()
    );
}

#[tokio::test]
async fn token_goes_only_to_the_hf_host() {
    let cdn = MockServer::start().await;
    Mock::given(path("/blob"))
        .and(header_exists("authorization"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&cdn)
        .await;
    Mock::given(path("/blob"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY.to_vec()))
        .mount(&cdn)
        .await;
    let hf = MockServer::start().await;
    Mock::given(path_regex(r"^/api/models/"))
        .and(header_exists("authorization"))
        .respond_with(ResponseTemplate::new(200).set_body_json(info_json(&sha(BODY))))
        .mount(&hf)
        .await;
    Mock::given(path(format!("/org/model/resolve/{COMMIT}/w.bin")))
        .and(header_exists("authorization"))
        .respond_with(ResponseTemplate::new(302).insert_header(
            "location",
            format!("{}/blob", cdn.uri().replace("127.0.0.1", "localhost")),
        ))
        .mount(&hf)
        .await;
    let site = site_not_listed().await;
    let dir = tempfile::tempdir().unwrap();
    let mut config = common::config(&site.uri(), &hf.uri(), dir.path());
    config.hf_token = Some("hf_secret".into());
    let out = Downloader::new(config)
        .unwrap()
        .download(&Request {
            repo: "org/model".into(),
            ..Request::default()
        })
        .await
        .unwrap();
    assert_eq!(std::fs::read(&out.files[0].local).unwrap(), BODY);
}

/// A torrent with one file `w.bin` inside folder `m`.
fn torrent() -> (Vec<u8>, String) {
    let info = Value::dict([
        (
            "files",
            Value::List(vec![Value::dict([
                ("length", Value::Int(BODY.len() as i64)),
                ("path", Value::List(vec![Value::str("w.bin")])),
            ])]),
        ),
        ("name", Value::str("m")),
        ("piece length", Value::Int(16384)),
        ("pieces", Value::bytes(sha1::Sha1::digest(BODY).to_vec())),
    ]);
    let v1 = hex::encode(sha1::Sha1::digest(encode(&info)));
    (encode(&Value::dict([("info", info)])), v1)
}

#[tokio::test]
async fn pirate_face_only_repo_through_web_seed() {
    let hf = MockServer::start().await;
    Mock::given(path_regex("^/api/models/"))
        .respond_with(
            ResponseTemplate::new(404).insert_header("x-error-code", "RepositoryNotFound"),
        )
        .mount(&hf)
        .await;
    let site = MockServer::start().await;
    let (bytes, v1) = torrent();
    let ws = format!("{}/api/ws/org/model/{COMMIT}/", site.uri());
    let magnet = format!(
        "magnet:?xt=urn:btih:{v1}&ws={}",
        percent_encoding::utf8_percent_encode(&ws, percent_encoding::NON_ALPHANUMERIC)
    );
    let entry = serde_json::json!({"repoId": "org/model", "revision": COMMIT, "hf": false, "magnet": magnet,
        "torrent": format!("/api/torrents/{v1}.torrent"), "files": [{"path": "w.bin", "sha256": sha(BODY)}]});
    Mock::given(path("/api/torrents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(entry))
        .mount(&site)
        .await;
    Mock::given(path(format!("/api/torrents/{v1}.torrent")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
        .mount(&site)
        .await;
    Mock::given(path(format!("/api/ws/org/model/{COMMIT}/m/w.bin")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY.to_vec()))
        .mount(&site)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let dl = Downloader::new(common::config(&site.uri(), &hf.uri(), dir.path())).unwrap();
    let out = dl
        .download(&Request {
            repo: "org/model".into(),
            ..Request::default()
        })
        .await
        .unwrap();
    assert_eq!(out.files[0].source, Source::WebSeed);
    assert_eq!(std::fs::read(&out.files[0].local).unwrap(), BODY);
}

#[tokio::test]
async fn hostile_commit_from_hugging_face_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let victim = dir.path().join("victim");
    std::fs::write(&victim, b"keep").unwrap();
    let hf = MockServer::start().await;
    // An absolute "commit" would make the snapshot path replace the victim file.
    let mut info = info_json(&sha(BODY));
    info["sha"] = victim.to_string_lossy().into_owned().into();
    Mock::given(path_regex(r"^/api/models/org/model/revision/main$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(info))
        .mount(&hf)
        .await;
    let site = site_not_listed().await;
    let dl = Downloader::new(common::config(&site.uri(), &hf.uri(), dir.path())).unwrap();
    let req = Request {
        repo: "org/model".into(),
        ..Request::default()
    };
    assert!(matches!(dl.download(&req).await, Err(Error::Unsafe(_))));
    assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
}

#[tokio::test]
async fn library_callers_get_repo_ids_checked() {
    let dir = tempfile::tempdir().unwrap();
    let dl = Downloader::new(common::config(
        "http://127.0.0.1:9",
        "http://127.0.0.1:9",
        dir.path(),
    ))
    .unwrap();
    for repo in ["org/../x", "/abs/x", "org\\x/y", "noslash"] {
        let req = Request {
            repo: repo.into(),
            ..Request::default()
        };
        assert!(
            matches!(dl.download(&req).await, Err(Error::Invalid(_))),
            "{repo}"
        );
    }
}

/// Two paths with the same content share one blob. Downloaded at once they must not share one
/// `.incomplete` file: one fetch, then the other finds the blob already placed.
#[tokio::test]
async fn same_blob_twice_is_fetched_once() {
    let hf = MockServer::start().await;
    let digest = sha(BODY);
    let sibling = |p: &str| serde_json::json!({"rfilename": p, "size": BODY.len(), "lfs": {"sha256": digest, "size": BODY.len()}});
    Mock::given(path_regex(r"^/api/models/org/model/revision/main$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "sha": COMMIT,
            "siblings": [sibling("a/w.bin"), sibling("b/w.bin")]
        })))
        .mount(&hf)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(format!(
            r"^/org/model/resolve/{COMMIT}/[ab]/w\.bin$"
        )))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(BODY.to_vec())
                .set_delay(std::time::Duration::from_millis(300)),
        )
        .expect(1)
        .mount(&hf)
        .await;
    let site = site_not_listed().await;
    let dir = tempfile::tempdir().unwrap();
    let dl = Downloader::new(common::config(&site.uri(), &hf.uri(), dir.path())).unwrap();
    let out = dl
        .download(&Request {
            repo: "org/model".into(),
            concurrency: 2,
            ..Request::default()
        })
        .await
        .unwrap();
    assert_eq!(out.files.len(), 2);
    for f in &out.files {
        assert_eq!(std::fs::read(&f.local).unwrap(), BODY, "{}", f.path);
    }
    let blobs = dir.path().join("hub/models--org--model/blobs");
    let names: Vec<_> = std::fs::read_dir(&blobs)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![digest.clone()],
        "only the verified blob is left"
    );
    hf.verify().await;
}

#[tokio::test]
async fn no_fsync_still_checks_every_byte() {
    let dir = tempfile::tempdir().unwrap();
    let site = site_not_listed().await;
    let req = Request {
        repo: "org/model".into(),
        ..Request::default()
    };
    let good = hf_server(BODY, &sha(BODY)).await;
    let mut cfg = common::config(&site.uri(), &good.uri(), dir.path());
    cfg.no_fsync = true;
    let out = Downloader::new(cfg).unwrap().download(&req).await.unwrap();
    assert_eq!(std::fs::read(&out.files[0].local).unwrap(), BODY);

    let bad_dir = tempfile::tempdir().unwrap();
    let bad = hf_server(b"tampered bytes of same-ish size", &sha(BODY)).await;
    let mut cfg = common::config(&site.uri(), &bad.uri(), bad_dir.path());
    cfg.no_fsync = true;
    let err = Downloader::new(cfg)
        .unwrap()
        .download(&req)
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::Verify { .. } | Error::Unavailable(_)),
        "{err}"
    );
}
