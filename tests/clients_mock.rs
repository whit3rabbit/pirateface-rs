//! The torrent-client adapters against mock servers: login and session handling, refusals, and the
//! seeding-tracker rewrite.
#![allow(clippy::unwrap_used)]

use pirateface::clients::{QBittorrent, Transmission, find};
use serde_json::json;
use wiremock::matchers::{body_partial_json, body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PUBLIC: &str = "udp://tracker.pirateface.co:1337/announce";
const OLD_KEY: &str = "http://tracker.pirateface.co:6970/0011/announce";
const MINE: &str = "http://tracker.pirateface.co:6970/abcd/announce";

async fn transmission(version: i64) -> (MockServer, Transmission) {
    let server = MockServer::start().await;
    // Without the session id Transmission answers 409 and names one; with it, the call goes through.
    Mock::given(method("POST"))
        .and(path("/transmission/rpc"))
        .and(header("X-Transmission-Session-Id", "sid1"))
        .and(body_partial_json(json!({"method": "session-get"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"result": "success", "arguments": {"rpc-version": version}})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(409).insert_header("X-Transmission-Session-Id", "sid1"))
        .with_priority(10)
        .mount(&server)
        .await;
    let url = format!("{}/transmission/rpc", server.uri());
    let t = Transmission::connect_to(url, None).await.unwrap();
    (server, t)
}

#[tokio::test]
async fn transmission_takes_the_session_id_and_rewrites_trackers() {
    let (server, t) = transmission(17).await;
    let torrents = json!({"result": "success", "arguments": {"torrents": [
        {"id": 1, "trackers": [{"announce": PUBLIC, "tier": 0, "id": 0}, {"announce": OLD_KEY, "tier": 1, "id": 1}]},
        {"id": 2, "trackers": [{"announce": "udp://elsewhere.example/announce", "tier": 0, "id": 0}]},
        {"id": 3, "trackers": [{"announce": PUBLIC, "tier": 0, "id": 0}, {"announce": MINE, "tier": 1, "id": 1}]},
    ]}});
    Mock::given(body_partial_json(json!({"method": "torrent-get"})))
        .and(header("X-Transmission-Session-Id", "sid1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(torrents))
        .mount(&server)
        .await;
    // The old keyed tracker goes, the public one stays, the account's own is appended as its own tier.
    let list = format!("{PUBLIC}\n\n{MINE}");
    Mock::given(body_partial_json(
        json!({"method": "torrent-set", "arguments": {"ids": [1], "trackerList": list}}),
    ))
    .respond_with(ResponseTemplate::new(200).set_body_json(json!({"result": "success"})))
    .expect(1)
    .mount(&server)
    .await;
    Mock::given(body_partial_json(
        json!({"method": "torrent-reannounce", "arguments": {"ids": [1]}}),
    ))
    .respond_with(ResponseTemplate::new(200).set_body_json(json!({"result": "success"})))
    .expect(1)
    .mount(&server)
    .await;
    let tally = t.update_trackers(MINE).await.unwrap();
    assert_eq!((tally.added, tally.current, tally.skipped), (1, 1, 1));
}

#[tokio::test]
async fn transmission_refuses_a_bad_login() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let url = format!("{}/transmission/rpc", server.uri());
    let err = Transmission::connect_to(url, Some("Basic eDp5".into()))
        .await
        .err()
        .unwrap();
    assert!(matches!(err, pirateface::Error::Refused(_)), "{err}");
}

async fn qbittorrent() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(path("/api/v2/auth/login"))
        .and(body_string_contains("username=u"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=s3cret; HttpOnly; path=/")
                .set_body_string("Ok."),
        )
        .mount(&server)
        .await;
    Mock::given(path("/api/v2/app/version"))
        .and(header("cookie", "SID=s3cret"))
        .respond_with(ResponseTemplate::new(200).set_body_string("v5.0.0"))
        .mount(&server)
        .await;
    // Anything without the session cookie is forbidden, as qBittorrent does.
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(403))
        .with_priority(10)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(403))
        .with_priority(10)
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn qbittorrent_logs_in_and_finds_by_any_hash() {
    let server = qbittorrent().await;
    let v2 = "ab".repeat(32);
    Mock::given(path("/api/v2/torrents/info"))
        .and(header("cookie", "SID=s3cret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"hash": &v2[..40], "infohash_v1": "", "infohash_v2": v2, "name": "m", "save_path": "/s",
             "state": "uploading", "progress": 1.0, "amount_left": 0}
        ])))
        .mount(&server)
        .await;
    let q = QBittorrent::connect_to(server.uri(), Some("u".into()), "p")
        .await
        .unwrap();
    let all = q.torrents().await.unwrap();
    assert_eq!(all[0].amount_left, 0);
    assert!(find(all.clone(), &[&v2.to_uppercase()]).is_some());
    assert!(find(all, &[&"cd".repeat(20)]).is_none());
}

#[tokio::test]
async fn qbittorrent_refuses_a_bad_login() {
    let server = qbittorrent().await;
    let err = QBittorrent::connect_to(server.uri(), Some("wrong".into()), "p")
        .await
        .err()
        .unwrap();
    assert!(matches!(err, pirateface::Error::Refused(_)), "{err}");
}

#[tokio::test]
async fn qbittorrent_adds_a_torrent_as_multipart() {
    let server = qbittorrent().await;
    Mock::given(path("/api/v2/torrents/add"))
        .and(header("cookie", "SID=s3cret"))
        .and(body_string_contains(
            "name=\"savepath\"\r\n\r\n/seeds/files\r\n",
        ))
        .and(body_string_contains(
            "filename=\"model.torrent\"\r\nContent-Type: application/x-bittorrent",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"added_torrent_ids":["x1"]}"#))
        .expect(1)
        .mount(&server)
        .await;
    let q = QBittorrent::connect_to(server.uri(), Some("u".into()), "p")
        .await
        .unwrap();
    let ids = q
        .add(b"d4:infod4:name1:aee", "/seeds/files", false)
        .await
        .unwrap();
    assert_eq!(ids, ["x1"]);
}

/// Newer builds name the session cookie after the port; a session that lapses is renewed once.
#[tokio::test]
async fn qbittorrent_keeps_a_port_named_cookie_and_logs_in_again() {
    let server = MockServer::start().await;
    Mock::given(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "QBT_SID_8080=fresh; HttpOnly; path=/")
                .set_body_string("Ok."),
        )
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(path("/api/v2/app/version"))
        .and(header("cookie", "QBT_SID_8080=fresh"))
        .respond_with(ResponseTemplate::new(200).set_body_string("v5.1.0"))
        .mount(&server)
        .await;
    // The session lapses once: the first listing is forbidden.
    Mock::given(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(403))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(path("/api/v2/torrents/info"))
        .and(header("cookie", "QBT_SID_8080=fresh"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    let q = QBittorrent::connect_to(server.uri(), Some("u".into()), "p")
        .await
        .unwrap();
    assert!(q.torrents().await.unwrap().is_empty());
}

/// The first poll after the recheck request can still show the state from before it: that is not the
/// recheck's answer.
#[tokio::test]
async fn qbittorrent_recheck_waits_for_the_check_to_start() {
    let server = qbittorrent().await;
    let v1 = "ef".repeat(20);
    let row = |state: &str, left: u64| {
        json!([{"hash": v1, "infohash_v1": v1, "infohash_v2": "", "name": "m", "save_path": "/s",
                "state": state, "progress": if left == 0 { 1.0 } else { 0.0 }, "amount_left": left}])
    };
    let info = |body: serde_json::Value, times: u64, priority: u8| {
        Mock::given(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .up_to_n_times(times)
            .with_priority(priority)
    };
    // Not there before the add; then stopped (before the recheck began), checking, complete.
    info(json!([]), 1, 1).mount(&server).await;
    info(row("stoppedDL", 5), 2, 2).mount(&server).await;
    info(row("checkingDL", 5), 1, 3).mount(&server).await;
    info(row("stoppedUP", 0), 100, 4).mount(&server).await;
    for p in [
        "/api/v2/torrents/add",
        "/api/v2/torrents/recheck",
        "/api/v2/torrents/start",
    ] {
        Mock::given(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .with_priority(1)
            .mount(&server)
            .await;
    }
    Mock::given(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let q = QBittorrent::connect_to(server.uri(), Some("u".into()), "p")
        .await
        .unwrap();
    let status = q
        .add_paused_and_recheck(
            b"d4:infod4:name1:aee",
            "/seeds/files",
            &v1,
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap();
    assert_eq!(status, pirateface::clients::Recheck::Seeding);
}

#[tokio::test]
async fn qbittorrent_recheck_never_removes_a_torrent_it_already_had() {
    let server = qbittorrent().await;
    let v1 = "cd".repeat(20);
    Mock::given(path("/api/v2/torrents/info"))
        .and(header("cookie", "SID=s3cret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"hash": v1, "infohash_v1": v1, "infohash_v2": "", "name": "m", "save_path": "/s",
             "state": "uploading", "progress": 1.0, "amount_left": 0}
        ])))
        .mount(&server)
        .await;
    // qBittorrent 5 answers 409 when it already has the torrent.
    Mock::given(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(409))
        .mount(&server)
        .await;
    Mock::given(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let q = QBittorrent::connect_to(server.uri(), Some("u".into()), "p")
        .await
        .unwrap();
    let err = q
        .add_paused_and_recheck(
            b"d4:infod4:name1:aee",
            "/seeds/files",
            &v1,
            std::time::Duration::from_secs(1),
        )
        .await
        .err()
        .unwrap();
    assert!(matches!(err, pirateface::Error::Refused(_)), "{err}");
}

#[cfg(unix)]
#[tokio::test]
async fn spill_checks_the_version_and_normalises_progress() {
    use pirateface::clients::Spill;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("spill.sock");
    let listener = tokio::net::UnixListener::bind(&sock).unwrap();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let (r, mut w) = s.into_split();
            let mut line = String::new();
            BufReader::new(r).read_line(&mut line).await.unwrap();
            let req: serde_json::Value = serde_json::from_str(&line).unwrap();
            let data = match req["op"].as_str() {
                Some("health") => json!({"version": "0.8.4"}),
                _ => {
                    json!({"torrents": [{"id": "t1", "v1": "aa", "v2": "", "name": "m", "output_dir": "/o",
                    "state": "running", "completed": false, "total_bytes": 100, "verified_bytes": 100,
                    "wanted_bytes": 80, "wanted_verified_bytes": 30}]})
                }
            };
            let reply = format!("{}\n", json!({"code": 0, "data": data}));
            w.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    let s = Spill::connect_at(sock).await.unwrap();
    let t = &s.torrents().await.unwrap()[0];
    // Not completed: never reported as 100%, and only wanted bytes count as left.
    assert!(t.progress < 1.0);
    assert_eq!(t.amount_left, 50);
}
