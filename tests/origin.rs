//! `pf origin` output and the live trust API (local mock server), pinned to what the Python client
//! prints and sends for the same input.

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

mod common;

use std::collections::HashMap;

use pirateface::Error;
use pirateface::api::SiteClient;
use pirateface::origin::{self, Json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

#[test]
fn json_output_matches_python_json_dumps() {
    let row: Json = serde_json::from_str(
        r#"{"source":"HF","repo_or_tag":"Qwen/Qwen3-8B","z":1.5e-07,"a":[1,{"k":null}],
            "name":"café 😀","big":1e16,"t":true,"e":{},"l":[],"n":2.0,"neg":-3}"#,
    )
    .unwrap();
    let hashed = vec![
        origin::Hashed {
            path: "m/a.bin".into(),
            sha256: "ab".repeat(32),
            size: 1572864,
        },
        origin::Hashed {
            path: "x y/\u{e9}.bin".into(),
            sha256: "cd".repeat(32),
            size: 5,
        },
    ];
    let origins = HashMap::from([("ab".repeat(32), vec![row])]);
    let findings = origin::findings(&hashed, &origins);
    // Python: json.dumps(findings, indent=2) for the same input. `\x5c` is a backslash.
    let expected = [
        "[",
        "  {",
        "    \"path\": \"m/a.bin\",",
        "    \"sha256\": \"abababababababababababababababababababababababababababababababab\",",
        "    \"size_bytes\": 1572864,",
        "    \"origins\": [",
        "      {",
        "        \"source\": \"HF\",",
        "        \"repo_or_tag\": \"Qwen/Qwen3-8B\",",
        "        \"z\": 1.5e-07,",
        "        \"a\": [",
        "          1,",
        "          {",
        "            \"k\": null",
        "          }",
        "        ],",
        "        \"name\": \"caf\x5cu00e9 \x5cud83d\x5cude00\",",
        "        \"big\": 1e+16,",
        "        \"t\": true,",
        "        \"e\": {},",
        "        \"l\": [],",
        "        \"n\": 2.0,",
        "        \"neg\": -3",
        "      }",
        "    ],",
        "    \"origin_label\": \"HF Qwen/Qwen3-8B\"",
        "  },",
        "  {",
        "    \"path\": \"x y/\x5cu00e9.bin\",",
        "    \"sha256\": \"cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd\",",
        "    \"size_bytes\": 5,",
        "    \"origins\": [],",
        "    \"origin_label\": \"No origin match\"",
        "  }",
        "]",
    ]
    .join("\n");
    assert_eq!(origin::to_json(&findings), expected);
    assert_eq!(
        origin::to_lines(&findings),
        [
            "m/a.bin  HF Qwen/Qwen3-8B",
            "x y/\u{e9}.bin  No origin match"
        ]
    );
    assert!(origin::failed(&findings, 0), "a file with no origin fails");
    assert!(!origin::failed(&findings[..1], 0));
    assert!(origin::failed(&findings[..1], 1), "a path error fails");
}

async fn client(server: &MockServer) -> SiteClient {
    let dir = tempfile::tempdir().unwrap();
    SiteClient::new(&common::config(
        &server.uri(),
        "http://127.0.0.1:9",
        dir.path(),
    ))
    .unwrap()
}

#[tokio::test]
async fn live_batches_of_200_without_credentials() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/trust/by-sha256"))
        .respond_with(|req: &Request| {
            assert!(req.headers.get("authorization").is_none());
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            let hashes = body["hashes"].as_array().unwrap();
            // Answer for the first hash only (uppercase key: the lowercase lookup is the fallback);
            // the rest are omitted, which means no origin.
            let first = hashes[0].as_str().unwrap();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": { first: [{"source": "hf", "repo_or_tag": "o/m"}, "junk"] }
            }))
        })
        .expect(2)
        .mount(&server)
        .await;
    let hashes: Vec<String> = (0..201).map(|i| format!("{i:064x}")).collect();
    let out = origin::lookup_live(&client(&server).await, &hashes)
        .await
        .unwrap();
    assert_eq!(out.len(), 201);
    assert_eq!(out[&hashes[0]].len(), 1, "non-object rows are dropped");
    assert_eq!(out[&hashes[200]].len(), 1, "second batch starts at 200");
    assert!(out[&hashes[1]].is_empty());
    let calls = server.received_requests().await.unwrap();
    let sizes: Vec<usize> = calls
        .iter()
        .map(|r| {
            serde_json::from_slice::<serde_json::Value>(&r.body).unwrap()["hashes"]
                .as_array()
                .unwrap()
                .len()
        })
        .collect();
    assert_eq!(sizes, [200, 1]);
}

async fn live_error(template: ResponseTemplate) -> Error {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/trust/by-sha256"))
        .respond_with(template)
        .mount(&server)
        .await;
    origin::lookup_live(&client(&server).await, &["ab".repeat(32)])
        .await
        .unwrap_err()
}

#[tokio::test]
async fn live_errors_are_reported_not_followed() {
    let e = live_error(ResponseTemplate::new(500)).await;
    assert!(matches!(&e, Error::Unreachable(m) if m == "HTTP Error 500: Internal Server Error"));
    let e = live_error(ResponseTemplate::new(404)).await;
    assert!(matches!(&e, Error::Unreadable(m) if m == "HTTP Error 404: Not Found"));
    let e = live_error(
        ResponseTemplate::new(302).insert_header("location", "http://127.0.0.1:9/elsewhere"),
    )
    .await;
    assert!(
        matches!(&e, Error::Unreachable(m) if m == "HTTP Error 302: Found"),
        "{e:?}"
    );
    let e = live_error(ResponseTemplate::new(202).set_body_string("{}")).await;
    assert_eq!(e.to_string(), "the site answered HTTP 202");
    let e = live_error(ResponseTemplate::new(200).set_body_string("[]")).await;
    assert_eq!(e.to_string(), "the site's answer was not a JSON object");
    let e = live_error(ResponseTemplate::new(200).set_body_string("<html>")).await;
    assert!(matches!(e, Error::Unreadable(_)));
}
