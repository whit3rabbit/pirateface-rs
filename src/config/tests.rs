//! Every variable `Config::from_env` reads, through a fake environment: the name, the default, the
//! parsing, and the errors. The Python client's `config.py` is the reference for names and defaults.

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use super::{
    Config, DEFAULT_API, DEFAULT_HF_ENDPOINT, flag_in, hf_hub_cache_in, hf_token_in, home,
    listen_addr, parse_listen, test_env, trust_api_base_in,
};

fn config(pairs: &[(&str, &str)]) -> Config {
    Config::from_env_in(&test_env(pairs)).unwrap()
}

fn error(pairs: &[(&str, &str)]) -> String {
    Config::from_env_in(&test_env(pairs))
        .expect_err("an error")
        .to_string()
}

fn addr(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

#[test]
fn defaults_match_the_python_client() {
    // HF_HOME points at a folder with no token file, so the default token lookup finds nothing.
    let dir = tempfile::tempdir().unwrap();
    let hf_home = dir.path().to_str().unwrap();
    let c = config(&[("HF_HOME", hf_home)]);
    assert_eq!(c.api, DEFAULT_API);
    assert_eq!(c.hf_endpoint, DEFAULT_HF_ENDPOINT);
    assert_eq!(c.hf_token, None);
    assert_eq!(c.cache_dir, home().join(".cache/pirateface"));
    assert_eq!(c.hf_cache, dir.path().join("hub"));
    assert_eq!(c.seeds_dir, home().join("pirateface-seeds"));
    assert_eq!(c.metadata_timeout, Duration::from_secs(30));
    assert_eq!(c.stall_timeout, Duration::from_secs(60));
    assert_eq!(c.pf_only_stall_timeout, Duration::from_secs(600));
    assert_eq!((c.upload_rate, c.download_rate), (0, 0));
    assert!(!c.no_upload && !c.no_dht && !c.hf_first && !c.no_rescue && !c.disabled);
    assert!(c.use_swarm);
    assert_eq!(c.listen_addr, addr("[::]:0"));
    assert!(c.swarm_dht());
    assert!(!c.quiet);
}

#[test]
fn flags_are_on_for_anything_but_empty_or_zero() {
    for (value, on) in [
        ("1", true),
        ("yes", true),
        ("false", true),
        ("0", false),
        ("", false),
    ] {
        assert_eq!(flag_in(&test_env(&[("F", value)]), "F"), on, "{value:?}");
    }
    assert!(!flag_in(&test_env(&[]), "F"));
}

#[test]
fn every_flag_reaches_its_field() {
    let on = |name: &str| config(&[(name, "1")]);
    assert!(on("PF_NO_UPLOAD").no_upload);
    assert!(on("PF_NO_DHT").no_dht);
    assert!(!on("PF_NO_DHT").swarm_dht());
    assert!(on("PF_HF_FIRST").hf_first);
    assert!(on("PF_NO_RESCUE").no_rescue);
    assert!(on("PF_DISABLE").disabled);
    assert!(!on("PF_NO_SWARM").use_swarm);
    assert!(on("PF_QUIET").quiet);
    // "0" is off, as in Python.
    assert!(!config(&[("PF_NO_DHT", "0")]).no_dht);
}

#[test]
fn urls_and_folders_come_from_their_variables() {
    let c = config(&[
        ("PF_API", "http://127.0.0.1:9/"),
        ("HF_ENDPOINT", "https://hf.example/"),
        ("PF_CACHE", "/tmp/pfc"),
        ("PIRATEFACE_SEEDS", "/tmp/seeds"),
        ("HF_HUB_CACHE", "/tmp/hub"),
    ]);
    assert_eq!(c.api, "http://127.0.0.1:9");
    assert_eq!(c.api_host().as_deref(), Some("127.0.0.1"));
    assert_eq!(c.hf_endpoint, "https://hf.example");
    assert_eq!(c.cache_dir, PathBuf::from("/tmp/pfc"));
    assert_eq!(c.swarm_dir(), PathBuf::from("/tmp/pfc/swarm"));
    assert_eq!(c.seeds_dir, PathBuf::from("/tmp/seeds"));
    assert_eq!(c.hf_cache, PathBuf::from("/tmp/hub"));
    // A blank value is the default, not an empty path.
    assert_eq!(
        config(&[("PF_CACHE", "  ")]).cache_dir,
        home().join(".cache/pirateface")
    );
}

#[test]
fn hub_cache_order_matches_huggingface_hub() {
    let env = [
        ("HF_HUB_CACHE", "/a"),
        ("HUGGINGFACE_HUB_CACHE", "/b"),
        ("HF_HOME", "/c"),
    ];
    assert_eq!(hf_hub_cache_in(&test_env(&env)), PathBuf::from("/a"));
    assert_eq!(hf_hub_cache_in(&test_env(&env[1..])), PathBuf::from("/b"));
    assert_eq!(
        hf_hub_cache_in(&test_env(&env[2..])),
        PathBuf::from("/c/hub")
    );
}

#[test]
fn hf_token_order() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("token"), "hf_home\n").unwrap();
    std::fs::write(dir.path().join("other"), "hf_path\n").unwrap();
    let home = dir.path().to_str().unwrap();
    let path = dir.path().join("other");
    let path = path.to_str().unwrap();
    let token = |pairs: &[(&str, &str)]| hf_token_in(&test_env(pairs));

    assert_eq!(
        token(&[("HF_TOKEN", " hf_a "), ("HUGGING_FACE_HUB_TOKEN", "hf_b")]).as_deref(),
        Some("hf_a")
    );
    assert_eq!(
        token(&[("HUGGING_FACE_HUB_TOKEN", "hf_b"), ("HF_HOME", home)]).as_deref(),
        Some("hf_b")
    );
    assert_eq!(
        token(&[("HF_TOKEN_PATH", path), ("HF_HOME", home)]).as_deref(),
        Some("hf_path")
    );
    assert_eq!(token(&[("HF_HOME", home)]).as_deref(), Some("hf_home"));
    assert_eq!(
        config(&[("HF_HOME", home)]).hf_token.as_deref(),
        Some("hf_home")
    );
}

#[test]
fn trust_api_base_is_optional() {
    assert_eq!(trust_api_base_in(&test_env(&[])), None);
    assert_eq!(
        trust_api_base_in(&test_env(&[("PF_API_BASE", "http://t.example/")])).as_deref(),
        Some("http://t.example")
    );
}

#[test]
fn timeouts_are_seconds() {
    let c = config(&[
        ("PF_METADATA_TIMEOUT", "1.5"),
        ("PF_STALL_TIMEOUT", " 2 "),
        ("PF_ONLY_STALL_TIMEOUT", "0"),
    ]);
    assert_eq!(c.metadata_timeout, Duration::from_millis(1500));
    assert_eq!(c.stall_timeout, Duration::from_secs(2));
    assert_eq!(c.pf_only_stall_timeout, Duration::ZERO);
    for name in [
        "PF_METADATA_TIMEOUT",
        "PF_STALL_TIMEOUT",
        "PF_ONLY_STALL_TIMEOUT",
    ] {
        for bad in ["soon", "-1", "inf", "1e20"] {
            let e = error(&[(name, bad)]);
            assert!(
                e.contains(name) && e.contains("seconds"),
                "{name}={bad}: {e}"
            );
        }
    }
}

#[test]
fn upload_rate_is_decimal_megabytes() {
    assert_eq!(
        config(&[("PF_MAX_UPLOAD_RATE", "5")]).upload_rate,
        5_000_000
    );
    assert_eq!(
        config(&[("PF_MAX_UPLOAD_RATE", "0.5")]).upload_rate,
        500_000
    );
    for bad in ["fast", "0", "-1", "3000"] {
        let e = error(&[("PF_MAX_UPLOAD_RATE", bad)]);
        assert!(e.contains("PF_MAX_UPLOAD_RATE"), "{bad}: {e}");
    }
}

#[test]
fn no_upload_refuses_an_upload_rate() {
    let e = error(&[("PF_NO_UPLOAD", "1"), ("PF_MAX_UPLOAD_RATE", "5")]);
    assert!(
        e.contains("PF_NO_UPLOAD can't be combined with PF_MAX_UPLOAD_RATE"),
        "{e}"
    );
}

#[test]
fn listen_takes_first_entry_with_a_port() {
    assert_eq!(parse_listen("0.0.0.0:0,[::]:0").ok(), Some(addr("[::]:0")));
    assert_eq!(
        parse_listen("0.0.0.0:6881,[::]:6881").ok(),
        Some(addr("[::]:6881"))
    );
    assert_eq!(
        parse_listen("127.0.0.1:0,[::1]:7000").ok(),
        Some(addr("[::1]:7000"))
    );
    assert_eq!(
        parse_listen("192.168.1.5:6881").ok(),
        Some(addr("192.168.1.5:6881"))
    );
}

#[test]
fn listen_refuses_what_it_cannot_bind() {
    assert!(parse_listen("eth0:6881").is_err());
    assert!(parse_listen("6881").is_err());
    assert!(error(&[("PF_LISTEN", "eth0:6881")]).contains("PF_LISTEN"));
}

#[test]
fn listen_follows_the_python_precedence() {
    assert_eq!(listen_addr(None, false).ok(), Some(addr("[::]:0")));
    assert_eq!(listen_addr(None, true).ok(), Some(addr("127.0.0.1:0")));
    // An explicit PF_LISTEN wins over PF_NO_INCOMING.
    assert_eq!(
        listen_addr(Some("0.0.0.0:6881"), true).ok(),
        Some(addr("[::]:6881"))
    );
}

#[test]
fn listen_variables_reach_the_config() {
    let c = config(&[("PF_NO_INCOMING", "1")]);
    assert_eq!(c.listen_addr, addr("127.0.0.1:0"));
    assert!(!c.swarm_dht(), "a loopback listener has no DHT");

    let c = config(&[("PF_LISTEN", "0.0.0.0:6881"), ("PF_NO_INCOMING", "1")]);
    assert_eq!(c.listen_addr, addr("[::]:6881"));
    assert!(c.swarm_dht());

    assert!(!config(&[("PF_LISTEN", "[::1]:0")]).swarm_dht());
}

#[test]
fn connections_default_one_and_bounded() {
    assert_eq!(config(&[]).connections, 1);
    assert_eq!(config(&[("PF_CONNECTIONS", " 4 ")]).connections, 4);
    assert_eq!(config(&[("PF_CONNECTIONS", "")]).connections, 1);
    for bad in ["0", "9", "two", "-1"] {
        assert!(
            error(&[("PF_CONNECTIONS", bad)])
                .contains("PF_CONNECTIONS must be a whole number from 1 to 8"),
            "{bad}"
        );
    }
}

#[test]
fn max_workers_default_eight_and_bounded() {
    assert_eq!(config(&[]).max_workers, 8);
    assert_eq!(config(&[("PF_MAX_WORKERS", "32")]).max_workers, 32);
    assert!(
        error(&[("PF_MAX_WORKERS", "33")])
            .contains("PF_MAX_WORKERS must be a whole number from 1 to 32")
    );
    assert!(error(&[("PF_MAX_WORKERS", "0")]).contains("from 1 to 32"));
}

#[test]
fn no_fsync_is_opt_in() {
    assert!(!config(&[]).no_fsync);
    assert!(!config(&[("PF_NO_FSYNC", "0")]).no_fsync);
    assert!(config(&[("PF_NO_FSYNC", "1")]).no_fsync);
}
