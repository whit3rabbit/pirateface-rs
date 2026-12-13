//! The Pirate Face account key (a `pfct_` community torrent key): from PIRATEFACE_KEY, else a file next
//! to the user's config, saved owner-only. It is sent only to PF_API, never anywhere else.

use std::path::PathBuf;
use std::sync::LazyLock;

use regex::Regex;

use crate::api::SiteClient;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::prompt::Ask;
use crate::util::atomic::{private_dir, write_bytes};

static SEEDING_TRACKER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^https?://[^ ]+:6970/[^ ]+/announce$").expect("static regex"));

/// %APPDATA% on Windows, else $XDG_CONFIG_HOME or ~/.config: where the Python client keeps it too.
pub fn key_file() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from)
    }
    .filter(|p| !p.as_os_str().is_empty())
    .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
    .unwrap_or_else(|| PathBuf::from(".config"));
    base.join("pirateface").join("key")
}

fn from_env() -> Option<String> {
    std::env::var("PIRATEFACE_KEY")
        .ok()
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty())
}

/// The saved key, or None. Never prompts.
pub fn read_key() -> Option<String> {
    from_env().or_else(|| {
        std::fs::read_to_string(key_file())
            .ok()
            .map(|k| k.trim().to_owned())
            .filter(|k| !k.is_empty())
    })
}

/// The key, asking for it (hidden) and saving it when there is none yet.
pub fn load_key(config: &Config, ask: &dyn Ask) -> Result<String> {
    if let Some(k) = read_key() {
        return Ok(k);
    }
    if ask.yes() {
        return Err(Error::Refused(format!(
            "set PIRATEFACE_KEY (from {}/settings)",
            config.api
        )));
    }
    eprintln!(
        "\n==> Your Pirate Face key: {}/settings -> Community torrent key",
        config.api
    );
    let key = ask.line("    Paste it (hidden): ", true)?;
    if !key.starts_with("pfct_") {
        return Err(Error::Refused(
            "that doesn't look like a Pirate Face key (starts with pfct_)".into(),
        ));
    }
    let path = key_file();
    if let Some(dir) = path.parent() {
        private_dir(dir)?;
    }
    // A credential: 0600 on every write, so a loose-mode file left from before does not keep it.
    write_bytes(&path, format!("{key}\n").as_bytes(), Some(0o600))?;
    eprintln!("    Saved to {}", path.display());
    Ok(key)
}

/// After the site rejected the key: delete the saved copy, unless the key came from the environment
/// (an env-var key may not be the one saved on disk).
pub fn forget_rejected_key() {
    if from_env().is_none() {
        let _ = std::fs::remove_file(key_file());
    }
}

/// This account's keyed seeding tracker (the :6970 URL /api/trackers lists last), or None without a
/// key or an answer. Trackers sit outside the info dict: adding one never changes an infohash.
pub async fn seeding_tracker(site: &SiteClient) -> Option<String> {
    let key = read_key()?;
    let mine = site.trackers(Some(&key)).await.pop()?;
    SEEDING_TRACKER.is_match(&mine).then_some(mine)
}

pub async fn seeding_tracker_or_fail(site: &SiteClient) -> Result<String> {
    if read_key().is_none() {
        return Err(Error::Refused(format!(
            "no Pirate Face key: set PIRATEFACE_KEY (from {}/settings)",
            site.base()
        )));
    }
    seeding_tracker(site).await.ok_or_else(|| {
        Error::Refused(format!(
            "could not get your seeding tracker from {}/api/trackers (key rejected or site down)",
            site.base()
        ))
    })
}
