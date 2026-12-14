//! The torrent clients' environment variables, read through a fake environment: QBT_*, TR_* and
//! SPILL_SOCKET with the Python client's defaults.

#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

#[cfg(unix)]
use std::path::PathBuf;

use super::qbittorrent::env_login;
// The spill client is a Unix socket, so it is not built elsewhere.
#[cfg(unix)]
use super::spill::default_socket_in;
use super::transmission::env_endpoint;
use crate::config::test_env;

#[cfg(unix)]
fn home() -> PathBuf {
    dirs::home_dir().unwrap()
}

#[test]
fn qbittorrent_defaults_to_the_local_web_ui() {
    let (base, user, pass) = env_login(&test_env(&[]));
    assert_eq!(base, "http://localhost:8080");
    assert_eq!((user, pass.as_str()), (None, ""));
}

#[test]
fn qbittorrent_reads_url_and_login() {
    let env = test_env(&[
        ("QBT_URL", "http://nas:8081/"),
        ("QBT_USER", " admin "),
        ("QBT_PASS", "secret"),
    ]);
    let (base, user, pass) = env_login(&env);
    assert_eq!(base, "http://nas:8081");
    assert_eq!(user.as_deref(), Some("admin"));
    assert_eq!(pass, "secret");
    // No user means no login, even with a password set.
    let (_, user, _) = env_login(&test_env(&[("QBT_USER", " "), ("QBT_PASS", "x")]));
    assert_eq!(user, None);
}

#[test]
fn transmission_defaults_to_the_local_rpc() {
    let (url, auth) = env_endpoint(&test_env(&[]));
    assert_eq!(url, "http://localhost:9091/transmission/rpc");
    assert_eq!(auth, None);
}

#[test]
fn transmission_host_forms() {
    let url = |host: &str| env_endpoint(&test_env(&[("TR_HOST", host)])).0;
    assert_eq!(url("nas:9091"), "http://nas:9091/transmission/rpc");
    assert_eq!(url("https://nas/"), "https://nas/transmission/rpc");
    assert_eq!(
        url("http://nas:9091/custom/rpc"),
        "http://nas:9091/custom/rpc"
    );
}

#[test]
fn transmission_auth_is_basic() {
    let (_, auth) = env_endpoint(&test_env(&[("TR_AUTH", "user:pass")]));
    assert_eq!(auth.as_deref(), Some("Basic dXNlcjpwYXNz"));
}

#[cfg(unix)]
#[test]
fn spill_socket_wins_and_expands_home() {
    let env = test_env(&[("SPILL_SOCKET", "/run/s.sock"), ("XDG_RUNTIME_DIR", "/r")]);
    assert_eq!(default_socket_in(&env, true), PathBuf::from("/run/s.sock"));
    assert_eq!(default_socket_in(&env, false), PathBuf::from("/run/s.sock"));
    let env = test_env(&[("SPILL_SOCKET", "~/s.sock")]);
    assert_eq!(default_socket_in(&env, false), home().join("s.sock"));
}

#[cfg(unix)]
#[test]
fn spill_platform_defaults() {
    let env = test_env(&[("XDG_RUNTIME_DIR", "/run/user/1")]);
    assert_eq!(
        default_socket_in(&env, true),
        home().join("Library/Application Support/spill/spill.sock")
    );
    assert_eq!(
        default_socket_in(&env, false),
        PathBuf::from("/run/user/1/spill.sock")
    );
    assert_eq!(
        default_socket_in(&test_env(&[]), false),
        home().join(".local/state/spill/spill.sock")
    );
}
