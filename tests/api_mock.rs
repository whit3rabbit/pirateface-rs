//! The site's answers mapped exactly as the Python client maps them, against a local mock server.

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

mod common;

use pirateface::Error;
use pirateface::api::{SiteAnswer, SiteClient};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn client(server: &MockServer) -> SiteClient {
    let dir = tempfile::tempdir().unwrap();
    SiteClient::new(&common::config(
        &server.uri(),
        "http://127.0.0.1:9",
        dir.path(),
    ))
    .unwrap()
}

async fn answer(status: u16, body: &str) -> Result<SiteAnswer, Error> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/torrents"))
        .and(query_param("repo", "org/model"))
        .respond_with(ResponseTemplate::new(status).set_body_string(body))
        .mount(&server)
        .await;
    client(&server).await.lookup("org/model", None).await
}

#[tokio::test]
async fn status_mapping() {
    assert_eq!(answer(404, "").await.unwrap(), SiteAnswer::NotListed);
    assert_eq!(
        answer(403, r#"{"error":"license"}"#).await.unwrap(),
        SiteAnswer::LicenseRequired
    );
    assert_eq!(answer(400, "").await.unwrap(), SiteAnswer::Unusable);
    assert_eq!(answer(200, "[1,2]").await.unwrap(), SiteAnswer::Unusable);
    // HTML from a proxy is an outage, never "accept the licence".
    assert!(matches!(
        answer(403, "<html>blocked</html>").await,
        Err(Error::Unreachable(_))
    ));
    assert!(matches!(answer(503, "").await, Err(Error::Unreachable(_))));
    assert!(matches!(answer(429, "").await, Err(Error::Unreachable(_))));
    let found = answer(200, r#"{"repoId":"org/model","revision":"abc","hf":false,"files":[{"path":"a","sha256":"00"}]}"#).await.unwrap();
    let entry = found.entry().unwrap();
    assert!(entry.pf_only());
    assert_eq!(entry.sha256s().get("a"), Some(&"00"));
}

#[tokio::test]
async fn never_follows_redirects() {
    let server = MockServer::start().await;
    Mock::given(path("/api/torrents"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", "https://elsewhere.example/steal"),
        )
        .mount(&server)
        .await;
    assert!(matches!(
        client(&server).await.lookup("org/model", None).await,
        Err(Error::Unreachable(_))
    ));
}

#[tokio::test]
async fn outage_latch_and_answer_memo() {
    let server = MockServer::start().await;
    Mock::given(path("/api/torrents"))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server).await;
    assert!(c.lookup("a/b", None).await.is_err());
    // Within the latch, no second request is made.
    assert!(matches!(
        c.lookup("c/d", None).await,
        Err(Error::Unreachable(_))
    ));

    let server = MockServer::start().await;
    Mock::given(path("/api/torrents"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server).await;
    for _ in 0..3 {
        assert_eq!(c.lookup("a/b", None).await.unwrap(), SiteAnswer::NotListed);
    }
}

#[tokio::test]
async fn torrent_bytes_only_from_site_paths() {
    let server = MockServer::start().await;
    Mock::given(path("/api/torrents/x.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"d4:infodee".to_vec()))
        .mount(&server)
        .await;
    let c = client(&server).await;
    assert!(
        c.torrent_bytes("/api/torrents/x.torrent")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        c.torrent_bytes("https://evil.example/x.torrent")
            .await
            .unwrap()
            .is_none()
    );
    assert!(c.torrent_bytes("//evil.example/x").await.unwrap().is_none());
}

/// Python's restore counts an unreadable or odd-shaped answer against that file and goes on with the
/// batch; only an unreachable site stops it.
#[tokio::test]
async fn restore_unreadable_answer_is_one_failed_file() {
    use pirateface::restore::{Outcome, send};
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/torrents/restore"))
        .respond_with(ResponseTemplate::new(200))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/torrents/restore"))
        .respond_with(ResponseTemplate::new(200).set_body_string("[1]"))
        .mount(&server)
        .await;
    let site = client(&server).await;
    let empty = send(&site, "pfct_x", b"d4:infod4:name1:aee".to_vec()).await;
    assert!(matches!(empty, Ok(Outcome::Unreadable(_))), "{empty:?}");
    let odd = send(&site, "pfct_x", b"d4:infod4:name1:aee".to_vec()).await;
    assert!(matches!(odd, Ok(Outcome::Unexpected)), "{odd:?}");
}

/// A 200 that is not JSON (an HTML page from a proxy) is one failed file, never a restore.
#[tokio::test]
async fn restore_non_json_success_is_unreadable() {
    use pirateface::restore::{Outcome, send};
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/torrents/restore"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>ok</html>"))
        .mount(&server)
        .await;
    let site = client(&server).await;
    let got = send(&site, "pfct_x", b"d4:infod4:name1:aee".to_vec()).await;
    assert!(matches!(got, Ok(Outcome::Unreadable(_))), "{got:?}");
}

/// The status decides before the body's shape: a refused key stops the batch even when the answer is
/// JSON that is not an object.
#[tokio::test]
async fn restore_refused_key_with_odd_body_is_auth_failed() {
    use pirateface::restore::{Outcome, send};
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/torrents/restore"))
        .respond_with(ResponseTemplate::new(403).set_body_string("\"forbidden\""))
        .mount(&server)
        .await;
    let site = client(&server).await;
    let got = send(&site, "pfct_x", b"d4:infod4:name1:aee".to_vec()).await;
    assert!(matches!(got, Ok(Outcome::AuthFailed(_))), "{got:?}");
}

/// A web seed may redirect within its own origin, never to another host: the second server is never
/// contacted.
#[tokio::test]
async fn web_seed_redirects_stay_on_their_origin() {
    let (seed, other) = (MockServer::start().await, MockServer::start().await);
    Mock::given(path("/away"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", format!("{}/x", other.uri())),
        )
        .mount(&seed)
        .await;
    Mock::given(path("/near"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/x"))
        .mount(&seed)
        .await;
    Mock::given(path("/x"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&seed)
        .await;
    Mock::given(path("/x"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&other)
        .await;
    let client = pirateface::net::webseed_client().unwrap();
    assert!(
        client
            .get(format!("{}/away", seed.uri()))
            .send()
            .await
            .is_err()
    );
    let near = client
        .get(format!("{}/near", seed.uri()))
        .send()
        .await
        .unwrap();
    assert_eq!(near.text().await.unwrap(), "ok");
}
