//! Submission checks against mock Hugging Face and Pirate Face servers: the version gate, the gated
//! refusal, the hash comparison, the licence choice and the request body. Nothing is added to a real
//! torrent client: every flow here stops before seeding (dry run or refusal).
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::BTreeMap;

use pirateface::download::Downloader;
use pirateface::prompt::Yes;
use pirateface::seed::checks::{self, Answers, BodyParts};
use pirateface::seed::{Seeder, SubmitArgs};
use serde_json::json;
use sha2::{Digest, Sha256};
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const WEIGHTS: &[u8] = b"weights";

fn sha(d: &[u8]) -> String {
    hex::encode(Sha256::digest(d))
}

async fn servers(min: &str, card: serde_json::Value, gated: bool) -> (MockServer, MockServer) {
    let (site, hf) = (MockServer::start().await, MockServer::start().await);
    Mock::given(path("/api/models/org/model/revision/main"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
        "sha": COMMIT, "gated": gated, "private": false, "cardData": card,
        "siblings": [
            {"rfilename": "w.safetensors", "lfs": {"sha256": sha(WEIGHTS), "size": WEIGHTS.len()}},
            {"rfilename": "config.json", "blobId": "1111111111111111111111111111111111111111"},
            {"rfilename": ".gitattributes", "blobId": "2222222222222222222222222222222222222222"}
        ]})))
        .mount(&hf)
        .await;
    Mock::given(path("/api/cli"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"minVersion": min})))
        .mount(&site)
        .await;
    Mock::given(path("/api/trackers"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("udp://tracker.pirateface.co:1337/announce\n"),
        )
        .mount(&site)
        .await;
    Mock::given(path("/api/licenses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "licenses": [{"id": "apache-2.0", "hfNames": ["apache-2.0"], "requiredFile": null},
                         {"id": "llama3", "hfNames": ["llama3"], "requiredFile": "LICENSE"}],
            "repoLicenses": []})))
        .mount(&site)
        .await;
    (site, hf)
}

fn folder(dir: &std::path::Path) -> std::path::PathBuf {
    let src = dir.join("model");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("w.safetensors"), WEIGHTS).unwrap();
    std::fs::write(src.join("config.json"), "{}").unwrap();
    std::fs::write(src.join("README.md"), "# card").unwrap();
    src
}

fn args(src: std::path::PathBuf, out: std::path::PathBuf) -> SubmitArgs {
    SubmitArgs {
        repo: "org/model".into(),
        src,
        revision: None,
        key: None,
        name: Some("model".into()),
        out: Some(out),
        direct: false,
        license: None,
        web_seed: None,
        dry_run: true,
        command: "pf submit",
        threads: 2,
    }
}

#[tokio::test]
async fn dry_run_builds_and_writes_the_torrent() {
    let (site, hf) = servers("0.1.0", json!({"license": "apache-2.0"}), false).await;
    let tmp = tempfile::tempdir().unwrap();
    let dl = Downloader::new(common::config(&site.uri(), &hf.uri(), tmp.path())).unwrap();
    let out = tmp.path().join("out");
    Seeder::new(&dl, &Yes)
        .submit_new(args(folder(tmp.path()), out.clone()))
        .await
        .unwrap();
    let torrent = std::fs::read(out.join("model.torrent")).unwrap();
    let meta = pirateface::torrent::TorrentMeta::parse(&torrent).unwrap();
    let mut paths: Vec<&str> = meta.files.iter().map(|f| f.path.as_str()).collect();
    paths.sort();
    assert_eq!(paths, ["README.md", "config.json", "w.safetensors"]);
    assert!(meta.info_hash_v2.is_some());
}

#[tokio::test]
async fn an_old_client_is_stopped_before_hashing() {
    let (site, hf) = servers("99.0.0", json!({"license": "apache-2.0"}), false).await;
    let tmp = tempfile::tempdir().unwrap();
    let dl = Downloader::new(common::config(&site.uri(), &hf.uri(), tmp.path())).unwrap();
    let out = tmp.path().join("out");
    let err = Seeder::new(&dl, &Yes)
        .submit_new(args(folder(tmp.path()), out.clone()))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("99.0.0"), "{err}");
    assert!(!out.exists());
}

#[tokio::test]
async fn a_gated_repo_is_refused_before_hashing() {
    let (site, hf) = servers("0.1.0", json!({"license": "apache-2.0"}), true).await;
    let tmp = tempfile::tempdir().unwrap();
    let dl = Downloader::new(common::config(&site.uri(), &hf.uri(), tmp.path())).unwrap();
    let out = tmp.path().join("out");
    let err = Seeder::new(&dl, &Yes)
        .submit_new(args(folder(tmp.path()), out.clone()))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("gated"), "{err}");
    assert!(!out.exists());
}

#[tokio::test]
async fn matching_hashes_take_the_commit_and_licence() {
    let (site, hf) = servers("0.1.0", json!({"license": "apache-2.0"}), false).await;
    let tmp = tempfile::tempdir().unwrap();
    let dl = Downloader::new(common::config(&site.uri(), &hf.uri(), tmp.path())).unwrap();
    let licenses = dl.site().licenses().await.unwrap();
    let sums = BTreeMap::from([
        ("w.safetensors".to_owned(), sha(WEIGHTS)),
        ("config.json".to_owned(), sha(b"{}")),
    ]);
    let mut answers = Answers {
        dry_run: false,
        skipped: Vec::new(),
        ask: &Yes,
    };
    let check = checks::check_hugging_face(
        dl.hf(),
        "org/model",
        None,
        None,
        &sums,
        &licenses,
        &mut answers,
    )
    .await
    .unwrap();
    assert_eq!(check.matched.as_deref(), Some("1 of the 1"));
    assert_eq!(check.revision.as_deref(), Some(COMMIT));
    let lic = checks::choose_license(
        "org/model",
        &check.license,
        &sums,
        &licenses,
        &mut answers,
        "x",
    )
    .unwrap();
    assert_eq!(lic.as_deref(), Some("apache-2.0"));
    let readme = tmp.path().join("README.md");
    std::fs::write(&readme, "# card").unwrap();
    let body = checks::request_body(BodyParts {
        repo: "org/model",
        revision: check.revision.as_deref(),
        license: lic.as_deref(),
        evidence: Some("e"),
        sums: &sums,
        data: b"d4:infod4:name1:aee",
        magnet: "magnet:?xt=urn:btih:aa".into(),
        readme: &readme,
        web_seed: None,
    })
    .unwrap();
    assert_eq!(body["manifest"].as_array().unwrap().len(), 2);
    assert_eq!(body["readme"], "# card");
    assert_eq!(body["submissionTermsVersion"], checks::TERMS_VERSION);
    // A licence that needs a file the torrent lacks is refused.
    let err = checks::choose_license("org/model", "llama3", &sums, &licenses, &mut answers, "x")
        .unwrap_err();
    assert!(err.to_string().contains("LICENSE"), "{err}");
}

#[tokio::test]
async fn a_mismatch_needs_a_revision_and_yes_will_not_guess_it() {
    let (site, hf) = servers("0.1.0", json!({}), false).await;
    let tmp = tempfile::tempdir().unwrap();
    let dl = Downloader::new(common::config(&site.uri(), &hf.uri(), tmp.path())).unwrap();
    let licenses = dl.site().licenses().await.unwrap();
    let sums = BTreeMap::from([("w.safetensors".to_owned(), sha(b"other bytes"))]);
    let mut answers = Answers {
        dry_run: false,
        skipped: Vec::new(),
        ask: &Yes,
    };
    let err = checks::check_hugging_face(
        dl.hf(),
        "org/model",
        None,
        None,
        &sums,
        &licenses,
        &mut answers,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("rerun without -y"), "{err}");
}

/// With no --name, a repo@revision pack is named <org>--<repo>@<commit_12> (Packing Standard v1.1,
/// upstream #417); with no commit it keeps the bare repo name.
#[tokio::test]
async fn an_unnamed_pack_follows_the_packing_standard() {
    let (site, hf) = servers("0.1.0", json!({"license": "apache-2.0"}), false).await;
    // The same answer for the pinned commit as for main.
    let body = reqwest::get(format!("{}/api/models/org/model/revision/main", hf.uri()))
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    Mock::given(path(format!("/api/models/org/model/revision/{COMMIT}")))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body.to_vec(), "application/json"))
        .mount(&hf)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let dl = Downloader::new(common::config(&site.uri(), &hf.uri(), tmp.path())).unwrap();
    for (revision, want) in [
        (Some(COMMIT.to_uppercase()), "org--model@0123456789ab"),
        (None, "model"),
    ] {
        let out = tmp.path().join(want);
        let a = SubmitArgs {
            name: None,
            revision,
            ..args(folder(tmp.path()), out.clone())
        };
        Seeder::new(&dl, &Yes).submit_new(a).await.unwrap();
        let torrent = std::fs::read(out.join(format!("{want}.torrent"))).unwrap();
        let meta = pirateface::torrent::TorrentMeta::parse(&torrent).unwrap();
        assert_eq!(meta.name, want);
    }
}
