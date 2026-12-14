//! The Smart Seeding heartbeat: its JSON body, the rate split, and the POST (to a mock site only).

#![cfg(feature = "torrent")]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use pirateface::fleet::HeldFile;
use pirateface::fleet::heartbeat::{
    Listed, Live, MAX_ACTIVE, Pending, complete, payload, send, split,
};
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn held(infohash: &str, path: &str, root: &str) -> HeldFile {
    HeldFile {
        path: path.into(),
        file_root: root.into(),
        infohash: infohash.into(),
        repo_id: "o/m".into(),
        torrent_name: "t".into(),
        size_bytes: 1,
        partial: false,
    }
}

fn hex(c: char, n: usize) -> String {
    c.to_string().repeat(n)
}

#[test]
fn startup_beat_reports_holdings_and_zero_rates() {
    let a = hex('a', 40);
    let r = hex('c', 64);
    let entries = vec![
        held(&a, "x", &r),
        held(&a.to_uppercase(), "y", ""), // root falls back to the infohash, lowercased
        held("not-hex", "z", "also-not-hex"),
    ];
    let body = payload(5, &entries, &Live::default());
    assert_eq!(
        body,
        json!({
            "pledged_bytes": 5,
            "active_file_count": 3,
            "active_infohashes": [a],
            "active_file_roots": [r, a],
            "download_bps": 0,
            "file_rates": [
                {"file_root": r, "upload_bps": 0, "download_bps": 0, "progress": 1.0},
                {"file_root": a, "upload_bps": 0, "download_bps": 0, "progress": 1.0},
            ],
        })
    );
}

#[test]
fn active_lists_stop_at_the_limit() {
    let entries: Vec<HeldFile> = (0..MAX_ACTIVE + 20)
        .map(|i| held(&format!("{i:040x}"), "f", ""))
        .collect();
    let body = payload(1, &entries, &Live::default());
    assert_eq!(
        body["active_infohashes"].as_array().unwrap().len(),
        MAX_ACTIVE
    );
    assert_eq!(
        body["active_file_roots"].as_array().unwrap().len(),
        MAX_ACTIVE
    );
    assert_eq!(body["active_file_count"], MAX_ACTIVE + 20);
}

#[test]
fn file_rates_use_live_numbers_and_held_wins_over_pending() {
    let a = hex('a', 40);
    let r1 = hex('1', 64);
    let r2 = hex('2', 64);
    let entries = vec![held(&a, "x", &r1)];
    let mut live = Live {
        download_bps: 9,
        ..Live::default()
    };
    live.rates.insert((a.clone(), "x".into()), (4, 0));
    live.rates.insert((a.clone(), "p".into()), (1, 9));
    live.progress.insert((a.clone(), "p".into()), 1.7);
    live.pending = vec![
        Pending {
            path: "x".into(), // also held: the held entry already listed it
            file_root: r2.clone(),
            infohash: a.clone(),
        },
        Pending {
            path: "p".into(),
            file_root: r2.clone(),
            infohash: a.clone(),
        },
        Pending {
            path: "q".into(),
            file_root: r2.clone(), // same root as p: listed once
            infohash: a.clone(),
        },
    ];
    let body = payload(1, &entries, &live);
    assert_eq!(body["download_bps"], 9);
    assert_eq!(
        body["file_rates"],
        json!([
            {"file_root": r1, "upload_bps": 4, "download_bps": 0, "progress": 1.0},
            {"file_root": r2, "upload_bps": 1, "download_bps": 9, "progress": 1.0},
        ])
    );
}

#[test]
fn pending_files_default_to_no_progress() {
    let live = Live {
        pending: vec![Pending {
            path: "p".into(),
            file_root: String::new(),
            infohash: hex('b', 40),
        }],
        ..Live::default()
    };
    let body = payload(1, &[], &live);
    assert_eq!(body["file_rates"][0]["progress"], 0.0);
    assert_eq!(body["active_file_count"], 0);
}

#[test]
fn partials_are_never_reported() {
    let mut p = held(&hex('a', 40), "x", "");
    p.partial = true;
    assert!(complete(&[p]).is_empty());
}

fn listed(path: &str, size: u64, done: u64) -> Listed {
    Listed {
        path: path.into(),
        size,
        done,
    }
}

#[test]
fn rates_split_evenly_with_the_remainder_first() {
    let files = vec![
        listed("a", 10, 10),
        listed("b", 10, 5),
        listed("c", 0, 0),
        listed("d", 10, 0),
    ];
    let (rates, progress) = split(&files, 10, 5);
    // Upload over all four (10 = 3+3+2+2); download over the two incomplete ones (5 = 3+2).
    assert_eq!(rates["a"], (3, 0));
    assert_eq!(rates["b"], (3, 3));
    assert_eq!(rates["c"], (2, 0));
    assert_eq!(rates["d"], (2, 2));
    assert_eq!(
        (progress["a"], progress["b"], progress["c"], progress["d"]),
        (1.0, 0.5, 1.0, 0.0)
    );
    let (rates, _) = split(&[listed("a", 10, 10)], 7, 7);
    assert_eq!(rates["a"], (7, 0), "nothing incomplete: no download share");
    assert!(split(&[], 1, 1).0.is_empty());
}

#[tokio::test]
async fn beat_posts_the_body_with_the_key() {
    let server = MockServer::start().await;
    let body = json!({"pledged_bytes": 1});
    Mock::given(method("POST"))
        .and(path("/api/smart-seed/heartbeat"))
        .and(header("authorization", "Bearer pfct_test"))
        .and(header("content-type", "application/json"))
        .and(body_json(&body))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let http = pirateface::net::site_client().unwrap();
    send(&http, &server.uri(), Some("pfct_test"), &body).await;
}

#[tokio::test]
async fn beat_without_a_key_sends_no_authorization_and_never_fails() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/smart-seed/heartbeat"))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&server)
        .await;
    let http = pirateface::net::site_client().unwrap();
    send(&http, &server.uri(), None, &json!({})).await;
    let reqs = server.received_requests().await.unwrap();
    assert!(!reqs[0].headers.contains_key("authorization"));
    // No site at all: still no error, no panic.
    send(&http, "http://127.0.0.1:9", None, &json!({})).await;
}
