//! A recheck stopped by a cancel (Ctrl-C): the torrent pf added leaves the client, one the client
//! already had stays.
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use pirateface::clients::{Client, QBittorrent, cleanup_pending};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

const V1: &str = "abababababababababababababababababababab";

fn row(state: &str) -> serde_json::Value {
    json!([{"hash": V1, "infohash_v1": V1, "infohash_v2": "", "name": "m", "save_path": "/s",
            "state": state, "progress": 0.0, "amount_left": 5}])
}

/// No login: the Web UI lets localhost in. `before` answers the listings made before the add.
async fn server(before: serde_json::Value, before_times: u64) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(path("/api/v2/app/version"))
        .respond_with(ResponseTemplate::new(200).set_body_string("v5.1.0"))
        .mount(&server)
        .await;
    Mock::given(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(before))
        .up_to_n_times(before_times)
        .with_priority(1)
        .mount(&server)
        .await;
    // After the add: rechecking for as long as the test runs.
    Mock::given(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(row("checkingDL")))
        .with_priority(2)
        .mount(&server)
        .await;
    for p in ["/api/v2/torrents/add", "/api/v2/torrents/recheck"] {
        Mock::given(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .mount(&server)
            .await;
    }
    server
}

async fn client(server: &MockServer) -> Client {
    Client::QBittorrent(
        QBittorrent::connect_to(server.uri(), None, "")
            .await
            .unwrap(),
    )
}

#[tokio::test]
async fn a_cancelled_recheck_removes_the_torrent_it_added() {
    // Two listings before the add: `recheck_until`'s own check, then qBittorrent's.
    let server = server(json!([]), 2).await;
    Mock::given(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server).await;
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(cleanup_pending(), "main must know to wait");
        stop.cancel();
    });
    let err = c
        .recheck_until(b"d4:infod4:name1:aee", "/seeds/files", V1, &cancel)
        .await
        .err()
        .unwrap();
    assert!(matches!(err, pirateface::Error::Cancelled), "{err}");
}

#[tokio::test]
async fn a_cancel_never_removes_a_torrent_the_client_already_had() {
    let server = server(row("uploading"), 100).await;
    Mock::given(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let c = client(&server).await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = c
        .recheck_until(b"d4:infod4:name1:aee", "/seeds/files", V1, &cancel)
        .await
        .err()
        .unwrap();
    assert!(matches!(err, pirateface::Error::Cancelled), "{err}");
}
