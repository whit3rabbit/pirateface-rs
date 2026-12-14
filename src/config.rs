//! Runtime settings. `Config::from_env()` reads the same environment variables as the Python client, so
//! the two can share a machine; library callers can also build a `Config` directly.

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

#[derive(Debug, Clone)]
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
    /// Listen port for the swarm, 0 = any (`PF_LISTEN`, "host:port" form accepted).
    pub listen_port: u16,
    /// Quiet output (`PF_QUIET`).
    pub quiet: bool,
    /// Verbose engine logs (`PF_DEBUG`).
    pub debug: bool,
}

/// True when an env var is set to anything but "" or "0" (the Python client's rule).
pub fn flag(name: &str) -> bool {
    std::env::var(name)
        .map(|v| !v.is_empty() && v != "0")
        .unwrap_or(false)
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn env_secs(name: &str, default: f64) -> Result<Duration> {
    match env_nonempty(name) {
        None => Ok(Duration::from_secs_f64(default)),
        Some(v) => v
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|s| s.is_finite() && *s >= 0.0)
            .map(Duration::from_secs_f64)
            .ok_or_else(|| Error::Invalid(format!("{name}: use a number of seconds (got {v:?})"))),
    }
}

pub fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// `HF_HOME`, else `~/.cache/huggingface`.
pub fn hf_home() -> PathBuf {
    env_nonempty("HF_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".cache").join("huggingface"))
}

/// The Hugging Face hub cache, resolved as huggingface_hub does.
pub fn hf_hub_cache() -> PathBuf {
    env_nonempty("HF_HUB_CACHE")
        .or_else(|| env_nonempty("HUGGINGFACE_HUB_CACHE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| hf_home().join("hub"))
}

/// The Hugging Face token: env vars first, then the token file `hf auth login` writes.
pub fn hf_token() -> Option<String> {
    if let Some(t) = env_nonempty("HF_TOKEN").or_else(|| env_nonempty("HUGGING_FACE_HUB_TOKEN")) {
        return Some(t.trim().to_owned());
    }
    let path = env_nonempty("HF_TOKEN_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| hf_home().join("token"));
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Base URL for the trust API behind `pf origin` (`PF_API_BASE`); unset means `PF_API`.
pub fn trust_api_base() -> Option<String> {
    env_nonempty("PF_API_BASE").map(|v| v.trim_end_matches('/').to_owned())
}

fn listen_port(value: &str) -> u16 {
    // PF_LISTEN is libtorrent's "0.0.0.0:0,[::]:0" form; librqbit takes a single port.
    value
        .split(',')
        .filter_map(|part| part.rsplit(':').next()?.trim().parse::<u16>().ok())
        .find(|p| *p != 0)
        .unwrap_or(0)
}

impl Config {
    /// Read every setting from the environment. Invalid numeric values are errors, not silent defaults.
    pub fn from_env() -> Result<Self> {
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
            hf_token: hf_token(),
            cache_dir,
            hf_cache: hf_hub_cache(),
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
            listen_port: env_nonempty("PF_LISTEN")
                .map(|v| listen_port(&v))
                .unwrap_or(0),
            quiet: flag("PF_QUIET"),
            debug: flag("PF_DEBUG"),
        })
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

#[cfg(test)]
mod tests {
    use super::listen_port;

    #[test]
    fn listen_port_takes_first_nonzero() {
        assert_eq!(listen_port("0.0.0.0:0,[::]:0"), 0);
        assert_eq!(listen_port("0.0.0.0:6881,[::]:6881"), 6881);
        assert_eq!(listen_port("[::]:7000"), 7000);
    }
}
