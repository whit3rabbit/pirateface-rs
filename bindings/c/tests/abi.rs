//! The exported C functions, called as C would, against mock servers (no swarm, no network).
//! The endpoints come from the process environment, so the calls run in a child process that gets
//! its own (see `the_c_abi_end_to_end`).

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::ffi::{CStr, CString, c_char, c_void};
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

use pirateface_c::*;
use sha2::{Digest, Sha256};
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

const COMMIT: &str = "89abcdef0123456789abcdef0123456789abcdef";
const BODY: &[u8] = b"{\"hidden_size\": 8}";

fn c(s: &str) -> CString {
    CString::new(s).unwrap()
}

/// Take ownership of a returned string.
unsafe fn take(p: *mut c_char) -> String {
    assert!(!p.is_null());
    let s = unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_owned();
    unsafe { pf_string_free(p) };
    s
}

fn last_code() -> String {
    let json: serde_json::Value = serde_json::from_str(&unsafe { take(pf_last_error()) }).unwrap();
    json["code"].as_str().unwrap().to_owned()
}

/// A token that is already cancelled. Leaked: the child exits right after.
fn token_cancelled() -> *const pf_cancel {
    let t = pf_cancel_new();
    // SAFETY: a live token from pf_cancel_new.
    unsafe { pf_cancel_cancel(t) };
    t
}

unsafe extern "C" fn count(event_json: *const c_char, user: *mut c_void) {
    let json = unsafe { CStr::from_ptr(event_json) }.to_str().unwrap();
    assert!(json.contains("\"kind\""));
    unsafe { &*(user as *const AtomicUsize) }.fetch_add(1, Ordering::SeqCst);
}

/// Set in the child process that runs the checks (see `the_c_abi_end_to_end`).
const CHILD: &str = "PF_C_ABI_CHILD";
/// The child's scratch folder.
const DIR: &str = "PF_C_ABI_DIR";

/// The endpoints come from the environment, and `set_var` is unsound once other threads exist (the
/// test harness and the mock servers' runtime have them). So the parent starts the mock servers and
/// runs this same test binary again with a cleared environment that names them; the child runs the
/// C calls and only reads its environment.
#[test]
fn the_c_abi_end_to_end() {
    if let Some(dir) = std::env::var_os(DIR).filter(|_| std::env::var_os(CHILD).is_some()) {
        // SAFETY: the checks call the C ABI as a C caller would, with valid arguments.
        unsafe { abi_checks(std::path::Path::new(&dir)) };
        return;
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    let hf = rt.block_on(async {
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
        // Doubles as the site: every other path is a 404 (not listed).
        hf
    });
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["the_c_abi_end_to_end", "--exact", "--nocapture"])
        .env_clear()
        // Windows sockets need SystemRoot; elsewhere this adds nothing.
        .envs(std::env::var_os("SYSTEMROOT").map(|v| ("SYSTEMROOT", v)))
        .env(CHILD, "1")
        .env(DIR, dir.path())
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path().join("cfg"))
        .env("PF_API", hf.uri())
        .env("HF_ENDPOINT", hf.uri())
        .env("PF_NO_RESCUE", "1")
        .env("PF_LOG", "off")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "child failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // The child must have run the checks, not filtered itself out.
    assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
    drop(rt);
}

/// # Safety
/// Called once, in the child process.
unsafe fn abi_checks(dir: &std::path::Path) {
    let opts = serde_json::json!({
        "hfToken": "", "useSwarm": false,
        "hfCache": dir.join("hub"), "cacheDir": dir.join("pf"),
    })
    .to_string();

    unsafe {
        assert!(!CStr::from_ptr(pf_version()).to_str().unwrap().is_empty());

        // Unknown option keys are refused, not ignored; `client` is reset to NULL.
        let mut client: *mut pf_client = ptr::dangling_mut();
        assert_eq!(
            pf_client_new(c("{\"hfEndpoint\": \"x\"}").as_ptr(), &mut client),
            PF_ERROR
        );
        assert_eq!(last_code(), "invalid");
        assert!(client.is_null());

        assert_eq!(pf_client_new(c(&opts).as_ptr(), &mut client), PF_OK);
        assert!(pf_last_error().is_null());

        // A full download, with events through the C callback.
        let events = AtomicUsize::new(0);
        let mut out: *mut c_char = ptr::null_mut();
        let req = c(r#"{"repo": "org/tiny"}"#);
        let user = &events as *const AtomicUsize as *mut c_void;
        let rc = pf_download(
            client,
            req.as_ptr(),
            Some(count),
            user,
            ptr::null(),
            &mut out,
        );
        assert_eq!(rc, PF_OK, "{:?}", pf_last_error());
        let got: serde_json::Value = serde_json::from_str(&take(out)).unwrap();
        assert_eq!(got["commit"], COMMIT);
        assert_eq!(got["files"][0]["source"], "hugging_face");
        let local = got["files"][0]["local"].as_str().unwrap().to_owned();
        assert_eq!(std::fs::read(&local).unwrap(), BODY);
        assert!(events.load(Ordering::SeqCst) >= 2);

        // pf_get: the cached file's path.
        let mut p: *mut c_char = ptr::null_mut();
        let rc = pf_get(
            client,
            c("org/tiny").as_ptr(),
            ptr::null(),
            c("config.json").as_ptr(),
            None,
            ptr::null_mut(),
            ptr::null(),
            &mut p,
        );
        assert_eq!(rc, PF_OK);
        assert_eq!(take(p), local);

        // Plan and lookup.
        let mut out: *mut c_char = ptr::null_mut();
        assert_eq!(pf_plan(client, req.as_ptr(), ptr::null(), &mut out), PF_OK);
        let plan: serde_json::Value = serde_json::from_str(&take(out)).unwrap();
        assert_eq!(plan["bytes"], BODY.len());
        let mut out: *mut c_char = ptr::null_mut();
        assert_eq!(
            pf_lookup(
                client,
                c("org/tiny").as_ptr(),
                ptr::null(),
                ptr::null(),
                &mut out
            ),
            PF_OK
        );
        assert!(take(out).contains("\"not_listed\""));

        // Errors: bad repo, bad JSON, NULLs, a cancelled token.
        let mut out: *mut c_char = ptr::null_mut();
        assert_eq!(
            pf_plan(
                client,
                c(r#"{"repo": "../x"}"#).as_ptr(),
                ptr::null(),
                &mut out
            ),
            PF_ERROR
        );
        assert_eq!(last_code(), "invalid");
        // A failure leaves NULL in `out`, not whatever the caller had there.
        let mut out: *mut c_char = ptr::dangling_mut();
        assert_eq!(
            pf_plan(client, c("{").as_ptr(), ptr::null(), &mut out),
            PF_ERROR
        );
        assert_eq!(last_code(), "invalid");
        assert!(out.is_null());
        let mut p: *mut c_char = ptr::dangling_mut();
        assert_eq!(
            pf_get(
                client,
                c("org/tiny").as_ptr(),
                ptr::null(),
                c("config.json").as_ptr(),
                None,
                ptr::null_mut(),
                token_cancelled(),
                &mut p,
            ),
            PF_ERROR
        );
        assert!(p.is_null());
        let mut out: *mut c_char = ptr::dangling_mut();
        let big = c(&format!(r#"{{"repo": "org/tiny", "concurrency": {}}}"#, 65));
        assert_eq!(
            pf_plan(client, big.as_ptr(), ptr::null(), &mut out),
            PF_ERROR
        );
        assert_eq!(last_code(), "invalid");
        assert!(out.is_null());
        assert_eq!(
            pf_plan(ptr::null(), req.as_ptr(), ptr::null(), &mut out),
            PF_ERROR
        );
        assert_eq!(last_code(), "invalid");
        assert_eq!(
            pf_plan(client, req.as_ptr(), ptr::null(), ptr::null_mut()),
            PF_ERROR
        );
        assert_eq!(last_code(), "invalid");
        assert_eq!(
            pf_download(
                client,
                req.as_ptr(),
                None,
                ptr::null_mut(),
                ptr::null(),
                ptr::null_mut()
            ),
            PF_ERROR
        );
        assert_eq!(last_code(), "invalid");
        assert_eq!(
            pf_get(
                client,
                c("org/tiny").as_ptr(),
                ptr::null(),
                c("config.json").as_ptr(),
                None,
                ptr::null_mut(),
                ptr::null(),
                ptr::null_mut()
            ),
            PF_ERROR
        );
        assert_eq!(last_code(), "invalid");
        assert_eq!(
            pf_lookup(
                client,
                c("org/tiny").as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null_mut()
            ),
            PF_ERROR
        );
        assert_eq!(last_code(), "invalid");
        let token = pf_cancel_new();
        pf_cancel_cancel(token);
        assert_eq!(
            pf_download(client, req.as_ptr(), None, ptr::null_mut(), token, &mut out),
            PF_ERROR
        );
        assert_eq!(last_code(), "cancelled");
        pf_cancel_free(token);
        assert!(out.is_null());

        pf_client_cancel_all(client);
        pf_client_free(client);
        pf_client_free(ptr::null_mut());
        pf_string_free(ptr::null_mut());
    }
}
