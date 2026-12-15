//! The shared binding core against mock servers (no swarm, no network).

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::sync::{Arc, Mutex};

use pirateface::Config;
use pirateface_bindings_shared::{
    BindError, ClientOptions, Core, EventData, Listener, RequestData, error,
};
use sha2::{Digest, Sha256};
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

const COMMIT: &str = "89abcdef0123456789abcdef0123456789abcdef";
const BODY: &[u8] = b"{\"hidden_size\": 8}";

struct Servers {
    rt: tokio::runtime::Runtime,
    hf: MockServer,
    site: MockServer,
}

fn servers() -> Servers {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (hf, site) = rt.block_on(async {
        let sha = hex::encode(Sha256::digest(BODY));
        let hf = MockServer::start().await;
        let info = serde_json::json!({"sha": COMMIT, "siblings": [{"rfilename": "config.json", "size": BODY.len(), "lfs": {"sha256": sha, "size": BODY.len()}}]});
        Mock::given(path("/api/models/org/tiny/revision/main"))
            .respond_with(ResponseTemplate::new(200).set_body_json(info))
            .mount(&hf)
            .await;
        Mock::given(path(format!("/org/tiny/resolve/{COMMIT}/config.json")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY.to_vec()))
            .mount(&hf)
            .await;
        let site = MockServer::start().await;
        Mock::given(path("/api/torrents"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&site)
            .await;
        (hf, site)
    });
    Servers { rt, hf, site }
}

fn core(s: &Servers, dir: &std::path::Path) -> Core {
    let mut c = Config::from_env().unwrap();
    c.api = s.site.uri();
    c.hf_endpoint = s.hf.uri();
    c.hf_token = None;
    c.cache_dir = dir.join("pf");
    c.hf_cache = dir.join("hub");
    c.hf_first = false;
    c.no_rescue = true;
    c.disabled = false;
    c.use_swarm = false;
    Core::with_config(c).unwrap()
}

fn tiny() -> RequestData {
    RequestData {
        repo: "org/tiny".into(),
        ..RequestData::default()
    }
}

#[test]
fn download_reports_events_and_places_bytes() {
    let s = servers();
    let dir = tempfile::tempdir().unwrap();
    let core = core(&s, dir.path());
    let seen: Arc<Mutex<Vec<EventData>>> = Arc::default();
    let sink = seen.clone();
    let listener: Listener = Arc::new(move |e| sink.lock().unwrap().push(e));
    let out = core
        .block_on(core.download(tiny(), Some(listener), None))
        .unwrap();
    assert_eq!(out.commit, COMMIT);
    assert_eq!(out.files[0].source, "hugging_face");
    assert_eq!(std::fs::read(&out.files[0].local).unwrap(), BODY);
    let kinds: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|e| e.kind.clone())
        .collect();
    assert_eq!(kinds.first().map(String::as_str), Some("plan"));
    assert!(kinds.iter().any(|k| k == "file_done"));
    // The JSON wire the C binding sends.
    let json = serde_json::to_value(&out).unwrap();
    assert_eq!(json["files"][0]["source"], "hugging_face");
    // Cached the second time, through `get`.
    let local = core
        .block_on(core.get("org/tiny".into(), None, "config.json".into(), None, None))
        .unwrap();
    assert_eq!(local, out.files[0].local);
}

#[test]
fn plan_lists_files_without_downloading() {
    let s = servers();
    let dir = tempfile::tempdir().unwrap();
    let core = core(&s, dir.path());
    let plan = core.block_on(core.plan(tiny(), None)).unwrap();
    assert_eq!(plan.source, "hugging_face");
    assert_eq!(plan.bytes, BODY.len() as u64);
    assert_eq!(plan.files[0].fingerprint.as_deref().map(str::len), Some(64));
    assert!(!dir.path().join("hub").exists());
}

#[test]
fn bad_repo_ids_are_invalid() {
    let s = servers();
    let dir = tempfile::tempdir().unwrap();
    let core = core(&s, dir.path());
    let req = RequestData {
        repo: "../etc".into(),
        ..RequestData::default()
    };
    assert_eq!(
        core.block_on(core.plan(req, None)).unwrap_err().code,
        "invalid"
    );
    let err = core
        .block_on(core.lookup("nope".into(), None, None))
        .unwrap_err();
    assert_eq!(err.code, "invalid");
}

#[test]
fn a_cancelled_handle_stops_the_call_and_the_client_keeps_working() {
    let s = servers();
    let dir = tempfile::tempdir().unwrap();
    let core = core(&s, dir.path());
    let h = core.new_cancel();
    h.cancel();
    let err = core
        .block_on(core.download(tiny(), None, Some(&h)))
        .unwrap_err();
    assert_eq!(err.code, "cancelled");
    core.cancel_all();
    assert!(core.block_on(core.download(tiny(), None, None)).is_ok());
}

#[test]
fn lookup_reports_not_listed() {
    let s = servers();
    let dir = tempfile::tempdir().unwrap();
    let core = core(&s, dir.path());
    let got = core
        .block_on(core.lookup("org/tiny".into(), None, None))
        .unwrap();
    assert_eq!(got.status, "not_listed");
}

#[test]
fn blocking_inside_a_runtime_is_refused() {
    let s = servers();
    let dir = tempfile::tempdir().unwrap();
    let core = core(&s, dir.path());
    let err =
        s.rt.block_on(async { core.block_on(async { Ok(()) }) })
            .unwrap_err();
    assert_eq!(err.code, "other");
}

#[test]
fn options_apply_and_refuse_bad_input() {
    let mut c = Config::from_env().unwrap();
    let o =
        ClientOptions::from_json(r#"{"hfToken": "  ", "useSwarm": false, "stallTimeoutSecs": 5}"#)
            .unwrap();
    o.apply(&mut c).unwrap();
    assert_eq!(c.hf_token, None);
    assert!(!c.use_swarm);
    assert_eq!(c.stall_timeout.as_secs(), 5);
    assert_eq!(
        ClientOptions::from_json("{\"hfEndpoint\": \"x\"}")
            .unwrap_err()
            .code,
        "invalid"
    );
    let o = ClientOptions::from_json(r#"{"noUpload": true, "uploadRate": 10}"#).unwrap();
    assert_eq!(o.apply(&mut c).unwrap_err().code, "invalid");
    let o = ClientOptions::from_json(r#"{"stallTimeoutSecs": -1}"#).unwrap();
    assert_eq!(o.apply(&mut c).unwrap_err().code, "invalid");
    let o = ClientOptions::from_json(r#"{"stallTimeoutSecs": 1e30}"#).unwrap();
    assert_eq!(o.apply(&mut c).unwrap_err().code, "invalid");
    let o = ClientOptions::from_json(r#"{"metadataTimeoutSecs": 1e30}"#).unwrap();
    assert_eq!(o.apply(&mut c).unwrap_err().code, "invalid");
    assert!(ClientOptions::from_json("").is_ok());

    let empty_local = RequestData {
        repo: "org/tiny".into(),
        local_dir: Some("   ".into()),
        ..RequestData::default()
    };
    assert_eq!(empty_local.validate().unwrap_err().code, "invalid");
}

#[test]
fn error_codes_and_messages() {
    use pirateface::Error;
    assert_eq!(error::code(&Error::Cancelled), "cancelled");
    assert_eq!(
        error::code(&Error::LicenseRequired("u".into())),
        "license_required"
    );
    assert_eq!(error::code(&Error::RateLimited("r".into())), "rate_limited");
    let e: BindError = Error::Other("bad\x1b[2Jtext".into()).into();
    assert_eq!(e.code, "other");
    assert_eq!(e.message, "bad\\x1b[2Jtext");
    assert_eq!(
        RequestData::from_json(r#"{"repo": "a/b", "bogus": 1}"#)
            .unwrap_err()
            .code,
        "invalid"
    );
}

#[test]
fn a_stuck_listener_does_not_stall_the_download() {
    let s = servers();
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(core(&s, dir.path()));
    let gate = Arc::new(Mutex::new(()));
    let held = gate.lock().unwrap();
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let (g, sink) = (gate.clone(), seen.clone());
    // Stuck on its first event (plan) until the gate opens, like a paused JS debugger.
    let listener: Listener = Arc::new(move |e| {
        let _held = g.lock().unwrap();
        sink.lock().unwrap().push(e.kind);
    });
    let c = core.clone();
    let call = std::thread::spawn(move || c.block_on(c.download(tiny(), Some(listener), None)));
    let placed = dir
        .path()
        .join("hub/models--org--tiny/snapshots")
        .join(COMMIT)
        .join("config.json");
    let t0 = std::time::Instant::now();
    while !placed.exists() {
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(10),
            "the download waited on the listener"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // The bytes are in place, but the call has not returned: it waits for event delivery.
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(!call.is_finished());
    drop(held);
    let out = call.join().unwrap().unwrap();
    assert_eq!(std::fs::read(&out.files[0].local).unwrap(), BODY);
    // Every event was handed over before the call returned, in order.
    let kinds = seen.lock().unwrap().clone();
    assert_eq!(kinds.first().map(String::as_str), Some("plan"));
    assert_eq!(kinds.last().map(String::as_str), Some("file_done"));
}
