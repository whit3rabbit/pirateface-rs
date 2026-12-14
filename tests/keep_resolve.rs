//! `pf keep resolve` as the Python client prints it: the witness answer mapped from a mock site, then
//! the pointer's entries, the JSON shape and the exit codes. The DHT side is handed in directly.

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

mod common;

use pirateface::api::SiteClient;
use pirateface::keep::record::{self, Entry};
use pirateface::keep::resolve::{self, Line};
use pirateface::keep::show::WARNING;
use pirateface::keep::witness::{self, Witness};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REPO: &str = "qwen/qwen3-0.6b";

async fn ask(status: u16, body: &str) -> Result<Witness, String> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/provenance"))
        .and(query_param("repo", REPO))
        .and(query_param("limit", "1"))
        .respond_with(ResponseTemplate::new(status).set_body_string(body))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let site = SiteClient::new(&common::config(
        &server.uri(),
        "http://127.0.0.1:9",
        dir.path(),
    ))
    .unwrap();
    witness::witness(&site, REPO).await
}

fn witnessed(files: &str, truncated: bool, withheld: bool) -> String {
    format!(
        r#"{{"repo":"Qwen/Qwen3-0.6B","entries":[{{"repoId":"other/x"}},{{"repoId":"Qwen/Qwen3-0.6B","revision":"c1899de289a04d12100db370d81485cdf75e47ca","witnessedAt":"2025-11-02T10:00:00Z"}}],"files":{files},"filesTruncated":{truncated},"withheld":{withheld}}}"#
    )
}

fn outs(lines: &[Line]) -> Vec<&str> {
    lines
        .iter()
        .filter_map(|l| match l {
            Line::Out(s) => Some(s.as_str()),
            _ => None,
        })
        .collect()
}

fn errs(lines: &[Line]) -> Vec<&str> {
    lines
        .iter()
        .filter_map(|l| match l {
            Line::Err(s) => Some(s.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn witness_answers() {
    let sha = "ab".repeat(32);
    let files = format!(
        r#"[{{"path":"model.safetensors","size":1503300328,"sha256":"{sha}"}},{{"path":"config.json"}},7]"#
    );
    let w = ask(200, &witnessed(&files, false, false)).await;
    let r = resolve::report(REPO, &w, None, false, true, false);
    assert_eq!(r.code, 1);
    assert_eq!(
        outs(&r.lines),
        [
            "Published by Qwen on Hugging Face",
            "Witnessed by Pirate Face on 2025-11-02 (revision c1899de, 2 files, at least 1.5 GB)",
            &format!("    {sha}    1503300328  model.safetensors"),
            "    -             ?  config.json",
        ]
    );
    assert_eq!(
        errs(&r.lines),
        ["no pointer for qwen/qwen3-0.6b on the DHT"]
    );

    let w = ask(200, &witnessed("[]", true, false)).await;
    let r = resolve::report(REPO, &w, None, false, true, false);
    assert_eq!(
        outs(&r.lines)[1],
        "Witnessed by Pirate Face on 2025-11-02 (revision c1899de)"
    );
    assert_eq!(outs(&r.lines)[2], "    (list truncated)");

    for (status, body, why) in [
        (404, "{}", "HTTP 404"),
        (200, "<html>", "the answer is not JSON"),
        (
            200,
            r#"{"repo":"a/b","entries":[]}"#,
            "the answer is not about this repo",
        ),
        (200, "[]", "the answer is not about this repo"),
    ] {
        let w = ask(status, body).await;
        assert_eq!(resolve::provenance(&w), "unreachable");
        let r = resolve::report(REPO, &w, None, false, false, false);
        assert_eq!(
            errs(&r.lines)[0],
            format!(
                "warning: could not get provenance from Pirate Face ({why}); continuing without it"
            )
        );
    }
    let w = ask(200, r#"{"repo":"qwen/qwen3-0.6b","entries":[]}"#).await;
    assert_eq!(resolve::provenance(&w), "none");
    let r = resolve::report(REPO, &w, None, false, false, false);
    assert_eq!(
        errs(&r.lines)[0],
        "warning: Pirate Face has no provenance record for qwen/qwen3-0.6b"
    );
}

#[tokio::test]
async fn unreachable_site() {
    let dir = tempfile::tempdir().unwrap();
    let site = SiteClient::new(&common::config(
        "http://127.0.0.1:9",
        "http://127.0.0.1:9",
        dir.path(),
    ))
    .unwrap();
    let w = witness::witness(&site, REPO).await;
    assert_eq!(w.unwrap_err(), "no answer from http://127.0.0.1:9");
}

#[tokio::test]
async fn withheld_stops_before_the_dht() {
    let w = ask(200, &witnessed("[]", false, true)).await;
    let r = resolve::withheld(REPO, &w, false, false).unwrap();
    assert_eq!(r.code, 1);
    assert_eq!(
        outs(&r.lines).last().unwrap(),
        &"Pirate Face withholds this model."
    );
    let r = resolve::withheld(REPO, &w, true, false).unwrap();
    let json: serde_json::Value = serde_json::from_str(outs(&r.lines)[0]).unwrap();
    assert_eq!(json["withheld"], true);
    assert_eq!(json["provenance"], "ok");
    assert!(json.get("t").is_none());
    let w = ask(200, &witnessed("[]", false, false)).await;
    assert!(resolve::withheld(REPO, &w, false, false).is_none());
}

#[tokio::test]
async fn pointer_text_and_json() {
    let e = Entry {
        ih: Some("a".repeat(40)),
        n: Some("Qwen3-0.6B".into()),
        sz: Some(1_503_300_328),
        f: Some(10),
        at: Some(1_765_000_000),
        note: Some("mirror".into()),
        ..Entry::default()
    };
    let value = record::merge(b"", REPO, &e).unwrap();
    let w = ask(200, &witnessed("[]", false, false)).await;
    let r = resolve::report(REPO, &w, Some((3, value.clone())), false, false, false);
    assert_eq!(r.code, 0);
    let magnet = format!("magnet:?xt=urn:btih:{}&dn=Qwen3-0.6B", "a".repeat(40));
    assert_eq!(
        outs(&r.lines),
        [
            "Published by Qwen on Hugging Face",
            "Witnessed by Pirate Face on 2025-11-02 (revision c1899de)",
            "",
            &format!("{REPO}: {WARNING}"),
            "",
            "    name       Qwen3-0.6B",
            "    size       1.5 GB",
            "    files      10",
            "    published  2025-12-06 05:46 UTC",
            "    note       mirror",
            &format!("    magnet     {magnet}"),
            "\nto fetch it and keep it findable:",
            &format!("    pf download \"{magnet}\""),
            &format!("    pf seed \"{magnet}\" FOLDER"),
            &format!("    pf keep publish \"{magnet}\" --repo {REPO}"),
        ]
    );

    let small = Entry {
        ih: Some("a".repeat(40)),
        n: Some("é".into()),
        at: Some(1),
        ..Entry::default()
    };
    let value = record::merge(b"", REPO, &small).unwrap();
    let r = resolve::report(
        REPO,
        &Err("HTTP 500".into()),
        Some((3, value)),
        true,
        false,
        false,
    );
    assert_eq!(r.code, 0);
    let want = format!(
        "{{\n  \"repo\": \"{REPO}\",\n  \"provenance\": \"unreachable\",\n  \"witness\": null,\n  \"withheld\": false,\n  \"seq\": 3,\n  \"warning\": \"{WARNING}\",\n  \"t\": [\n    {{\n      \"ih\": \"{a}\",\n      \"n\": \"\\u00e9\",\n      \"at\": 1,\n      \"magnet\": \"magnet:?xt=urn:btih:{a}&dn=%C3%A9\"\n    }}\n  ]\n}}",
        a = "a".repeat(40)
    );
    assert_eq!(outs(&r.lines), [want.as_str()]);
    let r = resolve::report(REPO, &Err("HTTP 500".into()), None, true, false, false);
    assert_eq!(r.code, 1);
    assert!(outs(&r.lines)[0].contains("\"seq\": null,\n  \"warning\""));
    assert!(outs(&r.lines)[0].ends_with("\"t\": []\n}"));
}

#[test]
fn hostile_pointer_text_cannot_add_or_restyle_lines() {
    // Anyone can sign a pointer: a newline in the note must not print a fake magnet line, and escapes
    // must not reach the terminal.
    let e = Entry {
        ih: Some("a".repeat(40)),
        n: Some("m\u{1b}[2J\u{202e}x".into()),
        note: Some("ok\n    magnet  magnet:?xt=urn:btih:evil".into()),
        ..Entry::default()
    };
    let value = record::encode(REPO, &[e]);
    let w = Err("down".to_owned());
    let r = resolve::report(REPO, &w, Some((1, value)), false, false, false);
    let lines = outs(&r.lines);
    assert!(
        lines
            .iter()
            .all(|l| !l.contains('\n') || l.starts_with('\n'))
    );
    assert!(
        lines
            .iter()
            .all(|l| !l.contains('\u{1b}') && !l.contains('\u{202e}'))
    );
    assert!(
        lines.contains(&"    name    m\\u{1b}[2J\\u{202e}x"),
        "{lines:?}"
    );
    assert!(lines.contains(&"    note    ok\\u{a}    magnet  magnet:?xt=urn:btih:evil"));
}
