//! Input limits and credential redaction: the same for every binding, so pinned here once.

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use pirateface::Config;
use pirateface_bindings_shared::limits::{
    MAX_CONCURRENCY, MAX_FILES, MAX_OPTIONS_JSON, MAX_PATH_BYTES, MAX_REQUEST_JSON,
};
use pirateface_bindings_shared::{ClientOptions, RequestData};

const TOKEN: &str = "hf_TESTtokenDoNotPrint0123456789";

fn req() -> RequestData {
    RequestData {
        repo: "org/tiny".into(),
        ..RequestData::default()
    }
}

#[test]
fn debug_never_shows_the_token() {
    let o = ClientOptions {
        hf_token: Some(TOKEN.into()),
        hf_cache: Some("/tmp/hub".into()),
        ..ClientOptions::default()
    };
    for shown in [format!("{o:?}"), format!("{o:#?}")] {
        assert!(!shown.contains(TOKEN), "{shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
        // The other fields are still there to debug with.
        assert!(shown.contains("/tmp/hub"), "{shown}");
    }
    // Unset stays visibly unset, so "no token" and "a token" can be told apart.
    assert!(format!("{:?}", ClientOptions::default()).contains("hf_token: None"));
}

#[test]
fn concurrency_is_capped() {
    let mut r = req();
    r.concurrency = MAX_CONCURRENCY;
    r.validate().unwrap();
    r.concurrency = MAX_CONCURRENCY + 1;
    assert_eq!(r.validate().unwrap_err().code, "invalid");
    r.concurrency = u32::MAX;
    assert_eq!(r.validate().unwrap_err().code, "invalid");
}

#[test]
fn request_sizes_are_capped() {
    let mut r = req();
    r.files = vec!["a".into(); MAX_FILES];
    r.validate().unwrap();
    r.files.push("a".into());
    assert_eq!(r.validate().unwrap_err().code, "invalid");

    let long = "a".repeat(MAX_PATH_BYTES + 1);
    let mut r = req();
    r.files = vec![long.clone()];
    assert_eq!(r.validate().unwrap_err().code, "invalid");
    let mut r = req();
    r.local_dir = Some(long.clone());
    assert_eq!(r.validate().unwrap_err().code, "invalid");
    let mut r = req();
    r.repo = long.clone();
    assert_eq!(r.validate().unwrap_err().code, "invalid");
    let mut r = req();
    r.revision = Some(long);
    assert_eq!(r.validate().unwrap_err().code, "invalid");

    // Checked before parsing: padding is enough to trip it.
    let big = format!(r#"{{"repo": "org/tiny"}}{}"#, " ".repeat(MAX_REQUEST_JSON));
    assert_eq!(RequestData::from_json(&big).unwrap_err().code, "invalid");
}

#[test]
fn option_sizes_and_timeouts_are_capped() {
    let big = format!("{{}}{}", " ".repeat(MAX_OPTIONS_JSON));
    assert_eq!(ClientOptions::from_json(&big).unwrap_err().code, "invalid");

    let mut c = Config::from_env().unwrap();
    let o = ClientOptions::from_json(r#"{"stallTimeoutSecs": 86400}"#).unwrap();
    o.apply(&mut c).unwrap();
    for bad in [
        r#"{"stallTimeoutSecs": 86401}"#,
        r#"{"metadataTimeoutSecs": 1e9}"#,
    ] {
        let o = ClientOptions::from_json(bad).unwrap();
        assert_eq!(o.apply(&mut c).unwrap_err().code, "invalid", "{bad}");
    }
    let o = ClientOptions {
        hf_cache: Some("a".repeat(MAX_PATH_BYTES + 1)),
        ..ClientOptions::default()
    };
    assert_eq!(o.apply(&mut c).unwrap_err().code, "invalid");

    // An oversized token is refused without echoing it back.
    let o = ClientOptions {
        hf_token: Some(TOKEN.repeat(100)),
        ..ClientOptions::default()
    };
    let e = o.apply(&mut c).unwrap_err();
    assert_eq!(e.code, "invalid");
    assert!(!e.message.contains(TOKEN), "{}", e.message);
}
