//! The `pf` binary with a bad environment: each invalid setting stops the command with a message naming
//! the variable, before any request. The child gets a cleared environment (HOME is a temp folder, the
//! site is an unreachable local port), so no real key, cache or torrent client is touched.

// Unix only: a cleared environment on Windows lacks what the runtime needs (SystemRoot).
#![cfg(all(unix, feature = "cli"))]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::path::Path;
use std::process::{Command, Output};

fn pf(home: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pf"))
        .args(args)
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("PF_API", "http://127.0.0.1:9")
        .env("HF_ENDPOINT", "http://127.0.0.1:9")
        .env("PF_LOG", "off")
        .envs(env.iter().copied())
        .output()
        .unwrap()
}

fn fails_naming(out: &Output, name: &str) {
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{name}: succeeded");
    assert!(err.contains(name), "{name}: stderr was {err:?}");
}

#[test]
fn invalid_settings_stop_pf_download() {
    let dir = tempfile::tempdir().unwrap();
    let cases: &[&[(&str, &str)]] = &[
        &[("PF_MAX_UPLOAD_RATE", "fast")],
        &[("PF_STALL_TIMEOUT", "soon")],
        &[("PF_METADATA_TIMEOUT", "-1")],
        &[("PF_ONLY_STALL_TIMEOUT", "x")],
        &[("PF_LISTEN", "eth0:6881")],
        &[("PF_NO_UPLOAD", "1"), ("PF_MAX_UPLOAD_RATE", "5")],
    ];
    for env in cases {
        let out = pf(dir.path(), &["download", "org/model"], env);
        fails_naming(&out, env.last().unwrap().0);
    }
}

#[test]
fn hashing_threads_reaches_pf_submit() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("m")).unwrap();
    for bad in ["0", "many"] {
        let out = pf(
            dir.path(),
            &["submit", "--repo", "o/m", "--dry-run", "m"],
            &[("PF_HASHING_THREADS", bad)],
        );
        fails_naming(&out, "PF_HASHING_THREADS");
    }
}
