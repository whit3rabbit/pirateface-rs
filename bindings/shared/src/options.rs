//! Settings a binding caller may change on top of `Config::from_env()`.
//!
//! The Pirate Face API and Hugging Face endpoint are deliberately not here: they decide where the key
//! and the HF token are sent, so they come only from the environment (`PF_API`, `HF_ENDPOINT`).

use std::path::PathBuf;
use std::time::Duration;

use pirateface::Config;
use serde::Deserialize;

use crate::error::{BindError, BindResult};
use crate::limits::{
    MAX_FIELD_BYTES, MAX_OPTIONS_JSON, MAX_PATH_BYTES, MAX_TIMEOUT_SECS, check_len,
};

/// `Debug` is written out below so the token never reaches a log line.
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct ClientOptions {
    /// Hugging Face token; unset keeps `HF_TOKEN` / the token file.
    pub hf_token: Option<String>,
    /// Hugging Face hub cache folder.
    pub hf_cache: Option<String>,
    /// Pirate Face's own cache folder.
    pub cache_dir: Option<String>,
    /// Try Hugging Face first, the swarm only when it fails.
    pub hf_first: Option<bool>,
    /// Use the in-process BitTorrent engine.
    pub use_swarm: Option<bool>,
    /// Skip Pirate Face entirely: plain Hugging Face downloads.
    pub disabled: Option<bool>,
    /// Share (almost) nothing while downloading.
    pub no_upload: Option<bool>,
    /// Swarm upload cap in bytes per second, 0 = unlimited.
    pub upload_rate: Option<u32>,
    /// Swarm download cap in bytes per second, 0 = unlimited.
    pub download_rate: Option<u32>,
    /// Seconds without bytes before a source counts as stalled.
    pub stall_timeout_secs: Option<f64>,
    /// Seconds a magnet may wait for its file list.
    pub metadata_timeout_secs: Option<f64>,
}

/// What `Debug` shows for a set token. Same marker as `Config`'s `Debug`.
pub const REDACTED: &str = "<redacted>";

impl std::fmt::Debug for ClientOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.fmt_redacted("ClientOptions", f)
    }
}

impl ClientOptions {
    /// `Debug` output with the token replaced by `REDACTED`, under `name`. The binding crates'
    /// own option types format through this, so there is one redaction rule.
    pub fn fmt_redacted(&self, name: &str, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(name)
            .field("hf_token", &self.hf_token.as_ref().map(|_| REDACTED))
            .field("hf_cache", &self.hf_cache)
            .field("cache_dir", &self.cache_dir)
            .field("hf_first", &self.hf_first)
            .field("use_swarm", &self.use_swarm)
            .field("disabled", &self.disabled)
            .field("no_upload", &self.no_upload)
            .field("upload_rate", &self.upload_rate)
            .field("download_rate", &self.download_rate)
            .field("stall_timeout_secs", &self.stall_timeout_secs)
            .field("metadata_timeout_secs", &self.metadata_timeout_secs)
            .finish()
    }
}

fn secs(name: &str, v: f64) -> BindResult<Duration> {
    if !v.is_finite() || v < 0.0 {
        return Err(BindError::invalid(format!(
            "{name}: use a number of seconds, 0 or more"
        )));
    }
    if v > MAX_TIMEOUT_SECS {
        return Err(BindError::invalid(format!(
            "{name}: use at most {MAX_TIMEOUT_SECS} seconds"
        )));
    }
    Duration::try_from_secs_f64(v).map_err(|_| {
        BindError::invalid(format!(
            "{name}: number of seconds is too large for a duration"
        ))
    })
}

fn folder(name: &str, v: &str) -> BindResult<PathBuf> {
    if v.trim().is_empty() {
        return Err(BindError::invalid(format!("{name}: give a folder path")));
    }
    check_len(name, v, MAX_PATH_BYTES)?;
    Ok(PathBuf::from(v))
}

impl ClientOptions {
    /// Parse the JSON form the C binding takes. Unknown keys are refused, so a typo is not ignored.
    pub fn from_json(text: &str) -> BindResult<Self> {
        check_len("options", text, MAX_OPTIONS_JSON)?;
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        serde_json::from_str(text).map_err(|e| BindError::invalid(format!("options: {e}")))
    }

    pub fn apply(&self, c: &mut Config) -> BindResult<()> {
        if let Some(t) = &self.hf_token {
            let t = t.trim();
            // Never quote the token in the message.
            check_len("hfToken", t, MAX_FIELD_BYTES)?;
            c.hf_token = (!t.is_empty()).then(|| t.to_owned());
        }
        if let Some(v) = &self.hf_cache {
            c.hf_cache = folder("hfCache", v)?;
        }
        if let Some(v) = &self.cache_dir {
            c.cache_dir = folder("cacheDir", v)?;
        }
        if let Some(v) = self.hf_first {
            c.hf_first = v;
        }
        if let Some(v) = self.use_swarm {
            c.use_swarm = v;
        }
        if let Some(v) = self.disabled {
            c.disabled = v;
        }
        if let Some(v) = self.no_upload {
            c.no_upload = v;
        }
        if let Some(v) = self.upload_rate {
            c.upload_rate = v;
        }
        if let Some(v) = self.download_rate {
            c.download_rate = v;
        }
        if let Some(v) = self.stall_timeout_secs {
            c.stall_timeout = secs("stallTimeoutSecs", v)?;
        }
        if let Some(v) = self.metadata_timeout_secs {
            c.metadata_timeout = secs("metadataTimeoutSecs", v)?;
        }
        // Same rule as PF_NO_UPLOAD with PF_MAX_UPLOAD_RATE.
        if c.no_upload && c.upload_rate > 0 {
            return Err(BindError::invalid(
                "noUpload can't be combined with an upload rate",
            ));
        }
        Ok(())
    }
}
