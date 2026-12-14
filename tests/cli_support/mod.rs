//! Runs the `pf` binary fully isolated: a cleared environment, every folder in a temp dir, the site and
//! Hugging Face at an unreachable port unless a test names a mock, torrent clients at dead addresses,
//! and stdin closed so every prompt refuses. Nothing real (key, cache, client) is ever touched.

#![allow(dead_code)]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::path::Path;
use std::process::{Command, Output, Stdio};

pub const DEAD: &str = "http://127.0.0.1:9";

pub fn pf(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pf"))
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir.join("cfg"))
        .env("PF_CACHE", dir.join("cache"))
        .env("HF_HUB_CACHE", dir.join("hub"))
        .env("PIRATEFACE_SEEDS", dir.join("seeds"))
        .env("OLLAMA_MODELS", dir.join("ollama"))
        .env("QBT_URL", DEAD)
        .env("TR_HOST", "127.0.0.1:9")
        .env("SPILL_SOCKET", dir.join("none.sock"))
        .env("PF_API", DEAD)
        .env("HF_ENDPOINT", DEAD)
        .env("PF_NO_SWARM", "1")
        .env("PF_NO_RESCUE", "1")
        .env("PF_LOG", "off")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// `pf` from async tests: the mock servers keep running while the child blocks.
pub async fn pf_async(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let dir = dir.to_owned();
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let env: Vec<(String, String)> = env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    tokio::task::spawn_blocking(move || {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        pf(&dir, &args, &env)
    })
    .await
    .unwrap()
}

pub fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

pub fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// Exit code and a stderr line, with both streams in the panic message.
pub fn fails_with(o: &Output, code: i32, needle: &str) {
    assert_eq!(
        o.status.code(),
        Some(code),
        "stdout {:?} stderr {:?}",
        out(o),
        err(o)
    );
    assert!(
        err(o).contains(needle) || out(o).contains(needle),
        "expected {needle:?}; stdout {:?} stderr {:?}",
        out(o),
        err(o)
    );
}
