//! The Pirate Face account key (a `pfct_` community torrent key): from PIRATEFACE_KEY, else a file next
//! to the user's config, saved owner-only. It is sent only to PF_API, never anywhere else.

use std::path::PathBuf;

use crate::api::SiteClient;
use crate::config::{Config, Env, env_path, env_text, process_env};
use crate::error::{Error, Result};
use crate::prompt::Ask;
use crate::util::atomic::{private_dir, write_bytes};

fn is_seeding_tracker(s: &str) -> bool {
    if s.chars().any(char::is_control) {
        return false;
    }
    let Ok(u) = url::Url::parse(s) else {
        return false;
    };
    if !matches!(u.scheme(), "http" | "https")
        || u.port() != Some(6970)
        || u.host_str().is_none()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return false;
    }
    let parts: Vec<&str> = u.path().split('/').filter(|p| !p.is_empty()).collect();
    parts.len() == 2 && parts[1] == "announce"
}

/// %APPDATA% on Windows, else $XDG_CONFIG_HOME or ~/.config: where the Python client keeps it too.
pub fn key_file() -> PathBuf {
    key_file_in(&process_env, cfg!(windows))
}

fn key_file_in(env: Env, windows: bool) -> PathBuf {
    let base = env_path(
        env,
        if windows {
            "APPDATA"
        } else {
            "XDG_CONFIG_HOME"
        },
    )
    .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
    .unwrap_or_else(|| PathBuf::from(".config"));
    base.join("pirateface").join("key")
}

fn from_env() -> Option<String> {
    key_in(&process_env)
}

fn key_in(env: Env) -> Option<String> {
    env_text(env, "PIRATEFACE_KEY")
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty())
}

/// The saved key, or None. Never prompts.
pub fn read_key() -> Option<String> {
    read_key_in(&process_env, cfg!(windows))
}

fn read_key_in(env: Env, windows: bool) -> Option<String> {
    key_in(env).or_else(|| {
        std::fs::read_to_string(key_file_in(env, windows))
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
    is_seeding_tracker(&mine).then_some(mine)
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{key_file_in, read_key_in};
    use crate::config::test_env;

    #[test]
    fn key_file_follows_the_platform_variable() {
        let env = test_env(&[("XDG_CONFIG_HOME", "/x"), ("APPDATA", "/a")]);
        assert_eq!(
            key_file_in(&env, false),
            std::path::Path::new("/x/pirateface/key")
        );
        assert_eq!(
            key_file_in(&env, true),
            std::path::Path::new("/a/pirateface/key")
        );
        let home = dirs::home_dir().unwrap().join(".config/pirateface/key");
        assert_eq!(
            key_file_in(&test_env(&[("XDG_CONFIG_HOME", "")]), false),
            home
        );
    }

    #[test]
    fn pirateface_key_wins_over_the_saved_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("pirateface")).unwrap();
        std::fs::write(dir.path().join("pirateface/key"), "pfct_file\n").unwrap();
        let cfg = dir.path().to_str().unwrap();
        let read = |pairs: &[(&str, &str)]| read_key_in(&test_env(pairs), false);
        assert_eq!(
            read(&[("XDG_CONFIG_HOME", cfg)]).as_deref(),
            Some("pfct_file")
        );
        assert_eq!(
            read(&[("XDG_CONFIG_HOME", cfg), ("PIRATEFACE_KEY", " pfct_env ")]).as_deref(),
            Some("pfct_env")
        );
        // A blank variable is no key: the file still counts.
        assert_eq!(
            read(&[("XDG_CONFIG_HOME", cfg), ("PIRATEFACE_KEY", " ")]).as_deref(),
            Some("pfct_file")
        );
    }
}
