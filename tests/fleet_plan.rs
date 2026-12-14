//! The Smart Seeding plan: parsing and the request, against a mock site only.

#![cfg(feature = "torrent")]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use pirateface::fleet::plan::{fetch, parse, url};
use serde_json::json;
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn good() -> serde_json::Value {
    json!({
        "budget_bytes": 1000,
        "allocated_bytes": 900.7,
        "models": [{
            "repo_id": "org/model",
            "infohash": "a".repeat(40),
            "reason": "scarce",
            "files": [
                {"path": "m.safetensors", "file_root": "r1", "size_bytes": 500, "seeders": 2, "leechers": "3"},
                {"path": "c.json", "size_bytes": 1.9}
            ]
        }],
        "evict": ["r9", 7]
    })
}

fn message(body: serde_json::Value) -> String {
    parse(&body).unwrap_err().to_string()
}

#[test]
fn parses_a_plan() {
    let p = parse(&good()).unwrap();
    assert_eq!((p.budget_bytes, p.allocated_bytes), (1000, 900));
    assert_eq!(p.models[0].repo_id, "org/model");
    assert_eq!(p.models[0].reason, "scarce");
    let f = &p.models[0].files;
    assert_eq!(
        (f[0].seeders, f[0].leechers, f[0].file_root.as_str()),
        (2, 3, "r1")
    );
    assert_eq!(
        (f[1].size_bytes, f[1].seeders, f[1].file_root.as_str()),
        (1, 0, "")
    );
    assert_eq!(p.evict, vec!["r9".to_string(), "7".to_string()]);
}

#[test]
fn missing_evict_is_empty() {
    let mut b = good();
    b["evict"] = json!(null);
    assert!(parse(&b).unwrap().evict.is_empty());
    b.as_object_mut().unwrap().remove("evict");
    assert!(parse(&b).unwrap().evict.is_empty());
}

#[test]
fn malformed_answers_say_why() {
    assert_eq!(
        message(json!([1])),
        "the Smart Seeding plan's answer is not an object"
    );
    let mut b = good();
    b.as_object_mut().unwrap().remove("models");
    assert_eq!(
        message(b),
        "the Smart Seeding plan's answer is malformed: 'models'"
    );
    let mut b = good();
    b["budget_bytes"] = json!(true);
    assert_eq!(
        message(b),
        "the Smart Seeding plan's answer is malformed: budget_bytes is missing or not a number"
    );
    let mut b = good();
    b["models"][0]["files"][0]
        .as_object_mut()
        .unwrap()
        .remove("size_bytes");
    assert_eq!(
        message(b),
        "the Smart Seeding plan's answer is malformed: size_bytes is missing or not a number"
    );
    let mut b = good();
    b["models"][0].as_object_mut().unwrap().remove("infohash");
    assert_eq!(
        message(b),
        "the Smart Seeding plan's answer is malformed: 'infohash'"
    );
    let mut b = good();
    b["models"][0]["files"][0]["seeders"] = json!("many");
    assert!(message(b).starts_with("the Smart Seeding plan's answer is malformed: "));
}

#[test]
fn url_carries_budget_and_holding() {
    let u = url("https://pf.test", 42, &["r1".into(), "r2".into()]).unwrap();
    assert_eq!(
        u.as_str(),
        "https://pf.test/api/smart-seed/plan?budget_bytes=42&holding=r1%2Cr2"
    );
    let u = url("https://pf.test", 42, &[]).unwrap();
    assert_eq!(u.query(), Some("budget_bytes=42"));
}

async fn answer(status: u16, body: &str) -> Result<pirateface::fleet::Plan, String> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/smart-seed/plan"))
        .respond_with(
            ResponseTemplate::new(status)
                .set_body_string(body)
                .insert_header("location", "https://elsewhere.test/"),
        )
        .mount(&server)
        .await;
    let http = pirateface::net::site_client().unwrap();
    fetch(&http, &server.uri(), 7, &[])
        .await
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn fetch_sends_the_budget_and_held_roots() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/smart-seed/plan"))
        .and(query_param("budget_bytes", "214748364800"))
        .and(query_param("holding", "r1,r2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(good()))
        .expect(1)
        .mount(&server)
        .await;
    let http = pirateface::net::site_client().unwrap();
    let p = fetch(&http, &server.uri(), 200 << 30, &["r1".into(), "r2".into()])
        .await
        .unwrap();
    assert_eq!(p.models.len(), 1);
}

#[tokio::test]
async fn fetch_without_holdings_sends_no_holding() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/smart-seed/plan"))
        .and(query_param_is_missing("holding"))
        .respond_with(ResponseTemplate::new(200).set_body_json(good()))
        .expect(1)
        .mount(&server)
        .await;
    let http = pirateface::net::site_client().unwrap();
    fetch(&http, &server.uri(), 7, &[]).await.unwrap();
}

#[tokio::test]
async fn fetch_failures_have_the_python_messages() {
    assert_eq!(
        answer(404, "").await.unwrap_err(),
        "the server does not offer a Smart Seeding plan yet: GET /api/smart-seed/plan is not deployed"
    );
    assert_eq!(
        answer(503, "").await.unwrap_err(),
        "the server answered 503 to the Smart Seeding plan request"
    );
    assert_eq!(
        answer(403, "").await.unwrap_err(),
        "the server refused the Smart Seeding plan request (HTTP 403)"
    );
    // Redirects are never followed: a 3xx is a refusal, and nothing is asked of the other host.
    assert_eq!(
        answer(302, "").await.unwrap_err(),
        "the server refused the Smart Seeding plan request (HTTP 302)"
    );
    assert!(
        answer(200, "<html>")
            .await
            .unwrap_err()
            .starts_with("could not reach the Smart Seeding plan: ")
    );
    assert_eq!(
        answer(200, "[]").await.unwrap_err(),
        "the Smart Seeding plan's answer is not an object"
    );
}

#[tokio::test]
async fn fetch_with_no_server_is_unreachable() {
    let http = pirateface::net::site_client().unwrap();
    let err = fetch(&http, "http://127.0.0.1:9", 7, &[])
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.starts_with("could not reach the Smart Seeding plan: "),
        "{err}"
    );
}
