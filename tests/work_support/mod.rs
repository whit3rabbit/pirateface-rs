//! Mock Hugging Face (Range-serving resolve URLs, model info) and a scripted Pirate Face work site for
//! the `pf work` tests. Nothing here reaches a real server, key or torrent client.
#![allow(dead_code, clippy::unwrap_used)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};

use pirateface::api::SiteClient;
use pirateface::hf::HfClient;
use pirateface::work::{Ctx, Job, Lane, NoProgress};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

#[path = "../common/mod.rs"]
mod common;

pub const KEY: &str = "pfct_00000000000000000000000000000000";
pub const REV: &str = "abc1234567890abcdef0123456789abcdef01234";
pub const HELD: &str = "6ad1f0c4-0c1e-4f8a-9a56-77f9a1c0b7d2";

pub fn trackers() -> Vec<String> {
    vec!["https://example.invalid/announce".into()]
}

/// One request a mock saw: (file or route, Authorization header, range start, range end).
pub type Seen = (String, Option<String>, u64, u64);

/// Serves `files` from /org/model/resolve/REV/PATH, honouring Range like the CDN.
#[derive(Clone, Default)]
pub struct HfFiles {
    pub files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    /// (path, range start) answered 404 instead.
    pub fail: Arc<Mutex<HashSet<(String, u64)>>>,
    pub seen: Arc<Mutex<Vec<Seen>>>,
}

impl HfFiles {
    pub fn new(files: &[(&str, Vec<u8>)]) -> Self {
        let me = HfFiles::default();
        *me.files.lock().unwrap() = files
            .iter()
            .map(|(p, d)| (p.to_string(), d.clone()))
            .collect();
        me
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    pub async fn mount(&self, server: &MockServer) {
        Mock::given(method("GET"))
            .and(path_regex("^/org/model/resolve/"))
            .respond_with(self.clone())
            .mount(server)
            .await;
    }
}

impl Respond for HfFiles {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let file = req
            .url
            .path()
            .splitn(6, '/')
            .nth(5)
            .unwrap_or_default()
            .to_owned();
        let auth = req
            .headers
            .get("authorization")
            .map(|v| v.to_str().unwrap().to_owned());
        let range = req
            .headers
            .get("range")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let (a, b) = range
            .trim_start_matches("bytes=")
            .split_once('-')
            .unwrap_or(("0", "0"));
        let (start, end): (u64, u64) = (a.parse().unwrap(), b.parse().unwrap());
        self.seen
            .lock()
            .unwrap()
            .push((file.clone(), auth, start, end));
        if self.fail.lock().unwrap().contains(&(file.clone(), start)) {
            return ResponseTemplate::new(404);
        }
        let files = self.files.lock().unwrap();
        let Some(data) = files.get(&file) else {
            return ResponseTemplate::new(404);
        };
        let last = end.min(data.len() as u64 - 1);
        ResponseTemplate::new(206)
            .insert_header(
                "Content-Range",
                format!("bytes {start}-{last}/{}", data.len()).as_str(),
            )
            .set_body_bytes(data[start as usize..=last as usize].to_vec())
    }
}

pub async fn hf_server(files: &HfFiles, gated: bool) -> MockServer {
    let hf = MockServer::start().await;
    files.mount(&hf).await;
    Mock::given(path(format!("/api/models/org/model/revision/{REV}")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"gated": gated, "private": false})),
        )
        .mount(&hf)
        .await;
    hf
}

/// A work site that answers lease polls and completions from scripts and records every call.
#[derive(Clone, Default)]
pub struct WorkSite {
    pub leases: Arc<Mutex<VecDeque<(u16, Value)>>>,
    pub renewals: Arc<Mutex<VecDeque<(u16, Value)>>>,
    pub completes: Arc<Mutex<VecDeque<(u16, Value)>>>,
    pub calls: Arc<Mutex<Vec<(String, Value)>>>,
}

fn answer((status, body): (u16, Value)) -> ResponseTemplate {
    match body {
        Value::Null => ResponseTemplate::new(status),
        b => ResponseTemplate::new(status).set_body_json(b),
    }
}

impl Respond for WorkSite {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let route = req.url.path().to_owned();
        let kind = if route.ends_with("/complete") {
            "complete"
        } else if body.get("release").is_some() {
            "release"
        } else if body.get("leaseId").is_some() {
            "renew"
        } else {
            "lease"
        };
        self.calls.lock().unwrap().push((kind.to_owned(), body));
        let next = match kind {
            "lease" => self
                .leases
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or((204, Value::Null)),
            "renew" => self
                .renewals
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or((200, json!({"ok": true}))),
            "complete" => self
                .completes
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or((200, json!({"ok": true, "status": "approved"}))),
            _ => (200, json!({"ok": true})),
        };
        answer(next)
    }
}

impl WorkSite {
    pub fn kinds(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(k, _)| k.clone())
            .collect()
    }

    pub fn script_leases(&self, answers: Vec<(u16, Value)>) {
        self.leases.lock().unwrap().extend(answers);
    }

    /// Mount the work routes, trackers and a block challenge naming `picks`.
    pub async fn mount(&self, server: &MockServer, picks: Value) {
        Mock::given(path_regex("^/api/work/"))
            .respond_with(self.clone())
            .mount(server)
            .await;
        Mock::given(path("/api/trackers"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("https://example.invalid/announce\n"),
            )
            .mount(server)
            .await;
        Mock::given(path("/api/block-challenge"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"challengeId": "c1", "pieceLength": 262144, "blocks": picks}),
            ))
            .mount(server)
            .await;
        Mock::given(path("/api/block-proofs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
            .mount(server)
            .await;
    }
}

pub fn sha(d: &[u8]) -> String {
    hex::encode(Sha256::digest(d))
}

/// A job for `files`, with their LFS sha256s.
pub fn job(lease: &str, files: &[(&str, Vec<u8>)]) -> Value {
    let files: Vec<Value> = files
        .iter()
        .map(|(p, d)| json!({"path": p, "size": d.len(), "sha256": sha(d)}))
        .collect();
    json!({"leaseId": lease, "repoId": "org/model", "revision": REV, "files": files})
}

pub fn parse(job: &Value) -> Job {
    Job::parse(job).unwrap()
}

pub fn config(site: &str, hf: &str, dir: &Path, token: Option<&str>) -> pirateface::Config {
    let mut c = common::config(site, hf, dir);
    c.hf_token = token.map(str::to_owned);
    c
}

pub fn ctx(site: &str, hf: &str, dir: &Path, lane: &str, token: Option<&str>) -> Ctx {
    let c = config(site, hf, dir, token);
    Ctx {
        site: Arc::new(SiteClient::new(&c).unwrap()),
        hf: Arc::new(HfClient::new(&c).unwrap()),
        key: KEY.into(),
        trackers: trackers(),
        lane: Lane {
            dir: dir.join("state"),
            name: Some(lane.to_owned()),
        },
        api: c.api.clone(),
        progress: Arc::new(NoProgress),
    }
}
