//! Runtime settings. `Config::from_env()` reads the same environment variables as the Python client, so
//! the two can share a machine; library callers can also build a `Config` directly.

use std::ffi::OsString;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use crate::error::{Error, Result};
use crate::util::size::parse_rate_mbps;

pub const DEFAULT_API: &str = "https://pirateface.co";
pub const DEFAULT_HF_ENDPOINT: &str = "https://huggingface.co";
/// The largest .torrent the site takes in an upload.
pub const MAX_UPLOAD_BYTES: usize = 3_000_000;
/// The largest .torrent this client reads from the site (the served copy adds trackers and web seeds).
pub const MAX_TORRENT_BYTES: usize = 4_000_000;
/// Below this a file is neither worth a per-file swarm nor identifiable by sha256.
pub const MIN_FILE_BYTES: u64 = 1 << 20;

#[derive(Clone)]
pub struct Config {
    /// Pirate Face base URL (`PF_API`).
    pub api: String,
    /// Hugging Face endpoint (`HF_ENDPOINT`).
    pub hf_endpoint: String,
    /// Hugging Face token (`HF_TOKEN`, `HUGGING_FACE_HUB_TOKEN`, then `$HF_HOME/token`).
    pub hf_token: Option<String>,
    /// Pirate Face's own cache: torrents, index, swarm downloads (`PF_CACHE`).
    pub cache_dir: PathBuf,
    /// Hugging Face hub cache (`HF_HUB_CACHE`, `HF_HOME/hub`).
    pub hf_cache: PathBuf,
    /// Links and .torrent files for seeding (`PIRATEFACE_SEEDS`).
    pub seeds_dir: PathBuf,
    /// How long a magnet may wait for its file list (`PF_METADATA_TIMEOUT`).
    pub metadata_timeout: Duration,
    /// No bytes for this long is a stall, when Hugging Face can finish the file (`PF_STALL_TIMEOUT`).
    pub stall_timeout: Duration,
    /// The stall limit when only Pirate Face has the repo (`PF_ONLY_STALL_TIMEOUT`).
    pub pf_only_stall_timeout: Duration,
    /// Swarm upload cap in bytes/s, 0 = unlimited (`PF_MAX_UPLOAD_RATE`, decimal MB/s).
    pub upload_rate: u32,
    /// Swarm download cap in bytes/s, 0 = unlimited.
    pub download_rate: u32,
    /// Share (almost) nothing while downloading (`PF_NO_UPLOAD`).
    pub no_upload: bool,
    /// No DHT: peers come from trackers only (`PF_NO_DHT`).
    pub no_dht: bool,
    /// Hugging Face first, swarm only when it fails (`PF_HF_FIRST`).
    pub hf_first: bool,
    /// Never ask the site to rescue an unlisted model (`PF_NO_RESCUE`).
    pub no_rescue: bool,
    /// Skip Pirate Face entirely: plain Hugging Face downloads (`PF_DISABLE`).
    pub disabled: bool,
    /// Use the in-process BitTorrent engine; when false, only the web seed and Hugging Face serve files
    /// (`PF_NO_SWARM`).
    pub use_swarm: bool,
    /// Where the swarm listens for peers, port 0 = any (`PF_LISTEN`; `PF_NO_INCOMING` = loopback only).
    /// A loopback address also turns the swarm's DHT off: no peer can reach it there.
    pub listen_addr: SocketAddr,
    /// Quiet output (`PF_QUIET`).
    pub quiet: bool,
    /// HTTP connections that fetch one large Hugging Face or web-seed file at once, 1 to
    /// `MAX_CONNECTIONS` (`PF_CONNECTIONS`, default 1). Also `pf work`'s `--connections` default.
    pub connections: usize,
    /// Files downloaded at once when a request leaves it at 0, 1 to `MAX_WORKERS` (`PF_MAX_WORKERS`,
    /// default 8, the Python client's `snapshot_download` worker count).
    pub max_workers: usize,
    /// Skip the fsync before a downloaded file is moved into place (`PF_NO_FSYNC`). Faster for many
    /// small files; after a crash a cached file can have the right size and the wrong bytes.
    pub no_fsync: bool,
}

/// Most files downloaded at once.
pub const MAX_WORKERS: usize = 32;

/// Most HTTP connections per file: the cap the Python client's `pf work` sets.
pub const MAX_CONNECTIONS: usize = 8;

/// A whole number from 1 to `max`, or `default` when unset or blank.
fn env_count(env: Env, name: &str, default: usize, max: usize) -> Result<usize> {
    let Some(raw) = env_nonempty(env, name) else {
        return Ok(default);
    };
    match raw.trim().parse::<usize>() {
        Ok(n) if (1..=max).contains(&n) => Ok(n),
        _ => Err(Error::Invalid(format!(
            "{name} must be a whole number from 1 to {max}, not {raw:?}"
        ))),
    }
}

/// One environment lookup. Edition 2024 makes `std::env::set_var` unsafe (forbidden in this crate), so
/// every reader takes one of these and tests pass a map instead of changing the process environment.
pub(crate) type Env<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// The real process environment.
pub(crate) fn process_env(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

/// A variable as UTF-8 text: unset or not UTF-8 is None, as with `std::env::var(..).ok()`.
pub(crate) fn env_text(env: Env, name: &str) -> Option<String> {
    env(name)?.into_string().ok()
}

/// A variable as a path: unset or empty is None. Not limited to UTF-8.
pub(crate) fn env_path(env: Env, name: &str) -> Option<PathBuf> {
    env(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// True when an env var is set to anything but "" or "0" (the Python client's rule).
pub fn flag(name: &str) -> bool {
    flag_in(&process_env, name)
}

pub(crate) fn flag_in(env: Env, name: &str) -> bool {
    env_text(env, name).is_some_and(|v| !v.is_empty() && v != "0")
}

fn env_nonempty(env: Env, name: &str) -> Option<String> {
    env_text(env, name).filter(|v| !v.trim().is_empty())
}

fn env_secs(env: Env, name: &str, default: f64) -> Result<Duration> {
    match env_nonempty(env, name) {
        None => Ok(Duration::from_secs_f64(default)),
        Some(v) => v
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|s| s.is_finite() && *s >= 0.0)
            // A finite value can still be too large for a Duration (from_secs_f64 would panic).
            .and_then(|s| Duration::try_from_secs_f64(s).ok())
            .ok_or_else(|| Error::Invalid(format!("{name}: use a number of seconds (got {v:?})"))),
    }
}

pub fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// `HF_HOME`, else `~/.cache/huggingface`.
pub fn hf_home() -> PathBuf {
    hf_home_in(&process_env)
}

fn hf_home_in(env: Env) -> PathBuf {
    env_nonempty(env, "HF_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".cache").join("huggingface"))
}

/// The Hugging Face hub cache, resolved as huggingface_hub does.
pub fn hf_hub_cache() -> PathBuf {
    hf_hub_cache_in(&process_env)
}

pub(crate) fn hf_hub_cache_in(env: Env) -> PathBuf {
    env_nonempty(env, "HF_HUB_CACHE")
        .or_else(|| env_nonempty(env, "HUGGINGFACE_HUB_CACHE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| hf_home_in(env).join("hub"))
}

/// The Hugging Face token: env vars first, then the token file `hf auth login` writes.
pub fn hf_token() -> Option<String> {
    hf_token_in(&process_env)
}

fn hf_token_in(env: Env) -> Option<String> {
    if let Some(t) =
        env_nonempty(env, "HF_TOKEN").or_else(|| env_nonempty(env, "HUGGING_FACE_HUB_TOKEN"))
    {
        return Some(t.trim().to_owned());
    }
    let path = env_nonempty(env, "HF_TOKEN_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| hf_home_in(env).join("token"));
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Base URL for the trust API behind `pf origin` (`PF_API_BASE`); unset means `PF_API`.
pub fn trust_api_base() -> Option<String> {
    trust_api_base_in(&process_env)
}

fn trust_api_base_in(env: Env) -> Option<String> {
    env_nonempty(env, "PF_API_BASE").map(|v| v.trim_end_matches('/').to_owned())
}

/// `PF_LISTEN` is libtorrent's comma-separated "ip:port" list; librqbit binds one address. Take the first
/// entry with a port (else the first entry); an unspecified IP becomes `[::]`, which librqbit binds
/// dual-stack, so "0.0.0.0:0,[::]:0" still covers both families.
fn parse_listen(value: &str) -> Result<SocketAddr> {
    let entries: Vec<SocketAddr> = value
        .split(',')
        .filter_map(|part| part.trim().parse().ok())
        .collect();
    let chosen = entries
        .iter()
        .find(|a| a.port() != 0)
        .or_else(|| entries.first())
        .ok_or_else(|| {
            Error::Invalid(format!(
                "PF_LISTEN: use ip:port, e.g. 0.0.0.0:6881 or [::]:0 (got {value:?})"
            ))
        })?;
    Ok(if chosen.ip().is_unspecified() {
        SocketAddr::from((Ipv6Addr::UNSPECIFIED, chosen.port()))
    } else {
        *chosen
    })
}

/// `PF_LISTEN` wins; else `PF_NO_INCOMING` binds loopback only; else every interface.
fn listen_addr(listen: Option<&str>, no_incoming: bool) -> Result<SocketAddr> {
    match listen {
        Some(v) => parse_listen(v),
        None if no_incoming => Ok(SocketAddr::from((IpAddr::V4(Ipv4Addr::LOCALHOST), 0))),
        None => Ok(SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))),
    }
}

impl Config {
    /// Read every setting from the environment. Invalid numeric values are errors, not silent defaults.
    pub fn from_env() -> Result<Self> {
        Self::from_env_in(&process_env)
    }

    pub(crate) fn from_env_in(env: Env) -> Result<Self> {
        let flag = |name| flag_in(env, name);
        let env_nonempty = |name| env_nonempty(env, name);
        let env_secs = |name, default| env_secs(env, name, default);
        let cache_dir = env_nonempty("PF_CACHE")
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(".cache").join("pirateface"));
        let upload_rate = match env_nonempty("PF_MAX_UPLOAD_RATE") {
            Some(v) => parse_rate_mbps(&v)
                .map_err(|e| Error::Invalid(format!("PF_MAX_UPLOAD_RATE: {e}")))?,
            None => 0,
        };
        let no_upload = flag("PF_NO_UPLOAD");
        if no_upload && upload_rate > 0 {
            return Err(Error::Invalid(
                "PF_NO_UPLOAD can't be combined with PF_MAX_UPLOAD_RATE".into(),
            ));
        }
        Ok(Config {
            api: env_nonempty("PF_API")
                .unwrap_or_else(|| DEFAULT_API.into())
                .trim_end_matches('/')
                .into(),
            hf_endpoint: env_nonempty("HF_ENDPOINT")
                .unwrap_or_else(|| DEFAULT_HF_ENDPOINT.into())
                .trim_end_matches('/')
                .into(),
            hf_token: hf_token_in(env),
            cache_dir,
            hf_cache: hf_hub_cache_in(env),
            seeds_dir: env_nonempty("PIRATEFACE_SEEDS")
                .map(PathBuf::from)
                .unwrap_or_else(|| home().join("pirateface-seeds")),
            metadata_timeout: env_secs("PF_METADATA_TIMEOUT", 30.0)?,
            stall_timeout: env_secs("PF_STALL_TIMEOUT", 60.0)?,
            pf_only_stall_timeout: env_secs("PF_ONLY_STALL_TIMEOUT", 600.0)?,
            upload_rate,
            download_rate: 0,
            no_upload,
            no_dht: flag("PF_NO_DHT"),
            hf_first: flag("PF_HF_FIRST"),
            no_rescue: flag("PF_NO_RESCUE"),
            disabled: flag("PF_DISABLE"),
            use_swarm: !flag("PF_NO_SWARM"),
            listen_addr: listen_addr(env_nonempty("PF_LISTEN").as_deref(), flag("PF_NO_INCOMING"))?,
            quiet: flag("PF_QUIET"),
            connections: env_count(env, "PF_CONNECTIONS", 1, MAX_CONNECTIONS)?,
            no_fsync: flag("PF_NO_FSYNC"),
            max_workers: env_count(
                env,
                "PF_MAX_WORKERS",
                crate::download::DEFAULT_CONCURRENCY,
                MAX_WORKERS,
            )?,
        })
    }

    /// Whether the in-process swarm looks peers up on the DHT. libtorrent runs the DHT on its listen
    /// sockets, so a loopback listener (`PF_NO_INCOMING`) leaves the Python client without one; pf's DHT
    /// client has a socket of its own on every interface, so it is turned off here to match.
    pub fn swarm_dht(&self) -> bool {
        !self.no_dht && !self.listen_addr.ip().is_loopback()
    }

    /// The host of the Pirate Face API, used to allowlist web seeds.
    pub fn api_host(&self) -> Option<String> {
        url::Url::parse(&self.api)
            .ok()?
            .host_str()
            .map(str::to_owned)
    }

    /// Where swarm downloads land before they are verified and copied into place.
    pub fn swarm_dir(&self) -> PathBuf {
        self.cache_dir.join("swarm")
    }

    /// Cached .torrent files, by v1 infohash.
    pub fn torrents_dir(&self) -> PathBuf {
        self.cache_dir.join("torrents")
    }
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("api", &self.api)
            .field("hf_endpoint", &self.hf_endpoint)
            .field("hf_token", &self.hf_token.as_ref().map(|_| "<redacted>"))
            .field("cache_dir", &self.cache_dir)
            .field("hf_cache", &self.hf_cache)
            .field("seeds_dir", &self.seeds_dir)
            .field("metadata_timeout", &self.metadata_timeout)
            .field("stall_timeout", &self.stall_timeout)
            .field("pf_only_stall_timeout", &self.pf_only_stall_timeout)
            .field("upload_rate", &self.upload_rate)
            .field("download_rate", &self.download_rate)
            .field("no_upload", &self.no_upload)
            .field("no_dht", &self.no_dht)
            .field("hf_first", &self.hf_first)
            .field("no_rescue", &self.no_rescue)
            .field("disabled", &self.disabled)
            .field("use_swarm", &self.use_swarm)
            .field("listen_addr", &self.listen_addr)
            .field("quiet", &self.quiet)
            .finish()
    }
}

/// A fake environment for tests: the named pairs, nothing else.
#[cfg(test)]
pub(crate) fn test_env<'a>(
    pairs: &'a [(&'a str, &'a str)],
) -> impl Fn(&str) -> Option<OsString> + 'a {
    move |name| {
        pairs
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| OsString::from(v))
    }
}

#[cfg(test)]
mod tests;
