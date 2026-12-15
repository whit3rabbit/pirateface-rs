//! Raw magnet / infohash targets, and the magnets the site and the cached index hand out.

use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

use crate::error::{Error, Result};
use crate::util::patterns::{is_hex, is_repo};
use crate::util::text::printable;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Magnet {
    /// v1 infohash, lowercase hex (btih in hex or base32 is accepted).
    pub v1: Option<String>,
    /// v2 infohash, lowercase hex (from `urn:btmh:1220...`).
    pub v2: Option<String>,
    pub name: Option<String>,
    pub trackers: Vec<String>,
    pub web_seeds: Vec<String>,
}

/// What `pf download` was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Repo(String),
    Magnet(Magnet),
}

pub const NOT_A_TARGET: &str = "is neither a repo id (author/model), a valid magnet URI or a bare infohash (40-hex v1, 64-hex v2)";

impl Target {
    pub fn parse(s: &str) -> Result<Self> {
        let t = s.trim();
        if t.get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("magnet:?"))
        {
            return Magnet::parse(t).map(Target::Magnet);
        }
        if is_hex(t, 40) {
            return Ok(Target::Magnet(Magnet {
                v1: Some(t.to_ascii_lowercase()),
                ..Magnet::default()
            }));
        }
        if is_hex(t, 64) {
            return Ok(Target::Magnet(Magnet {
                v2: Some(t.to_ascii_lowercase()),
                ..Magnet::default()
            }));
        }
        if is_repo(t) {
            return Ok(Target::Repo(t.to_owned()));
        }
        Err(Error::Invalid(format!("{} {NOT_A_TARGET}", printable(s))))
    }
}

fn decode(v: &str) -> String {
    percent_decode_str(&v.replace('+', " "))
        .decode_utf8_lossy()
        .into_owned()
}

/// A magnet query string as decoded (key, value) pairs, in order (parse_qs keeps repeats too).
pub fn query_pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect()
}

/// A btih value (hex or base32) as lowercase hex.
pub fn btih_hex(digest: &str) -> Option<String> {
    if is_hex(digest, 40) {
        return Some(digest.to_ascii_lowercase());
    }
    if digest.len() == 32 {
        return data_encoding::BASE32
            .decode(digest.to_ascii_uppercase().as_bytes())
            .ok()
            .map(hex::encode);
    }
    None
}

impl Magnet {
    /// Parse a magnet URI. At least one infohash (v1 or v2) must be present.
    pub fn parse(uri: &str) -> Result<Self> {
        let bad = || Error::Invalid(format!("{} {NOT_A_TARGET}", printable(uri)));
        let query = uri
            .get(8..)
            .filter(|_| uri[..8].eq_ignore_ascii_case("magnet:?"))
            .ok_or_else(bad)?;
        let mut m = Magnet::default();
        for (k, v) in query_pairs(query) {
            match k.as_str() {
                "xt" => {
                    if let Some(d) = v.strip_prefix("urn:btih:") {
                        m.v1 = Some(btih_hex(d).ok_or_else(bad)?);
                    } else if let Some(d) = v.strip_prefix("urn:btmh:1220") {
                        if !is_hex(d, 64) {
                            return Err(bad());
                        }
                        m.v2 = Some(d.to_ascii_lowercase());
                    }
                }
                "dn" => m.name = Some(v),
                "tr" => m.trackers.push(v),
                "ws" => m.web_seeds.push(v),
                _ => {}
            }
        }
        if m.v1.is_none() && m.v2.is_none() {
            return Err(bad());
        }
        Ok(m)
    }

    /// The magnet URI, xt values written literally and URL values fully quoted.
    pub fn to_uri(&self) -> String {
        let q = |s: &str| utf8_percent_encode(s, NON_ALPHANUMERIC).to_string();
        let mut parts = Vec::new();
        if let Some(v1) = &self.v1 {
            parts.push(format!("xt=urn:btih:{v1}"));
        }
        if let Some(v2) = &self.v2 {
            parts.push(format!("xt=urn:btmh:1220{v2}"));
        }
        if let Some(n) = &self.name {
            parts.push(format!("dn={}", q(n)));
        }
        parts.extend(self.trackers.iter().map(|t| format!("tr={}", q(t))));
        parts.extend(self.web_seeds.iter().map(|w| format!("ws={}", q(w))));
        format!("magnet:?{}", parts.join("&"))
    }

    /// A short id for messages: v1 if known, else v2.
    pub fn id(&self) -> &str {
        self.v1.as_deref().or(self.v2.as_deref()).unwrap_or("?")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SITE: &str = "magnet:?xt=urn:btih:3cde64a976b4935500d86ba090b14cd47ffebfa7&xt=urn:btmh:122064e23d3f3ef3c1353233eeab071a0ce2cb08b764aa29141462303b718753a977&tr=udp%3A%2F%2Ftracker.pirateface.co%3A6969%2Fannounce&ws=https%3A%2F%2Fpirateface.co%2Fapi%2Fws%2FQwen%2FQwen3-0.6B%2Fc1899de289a04d12100db370d81485cdf75e47ca%2F";

    #[test]
    fn parses_site_magnet() {
        let m = Magnet::parse(SITE).unwrap();
        assert_eq!(
            m.v1.as_deref(),
            Some("3cde64a976b4935500d86ba090b14cd47ffebfa7")
        );
        assert!(m.v2.as_deref().unwrap().starts_with("64e23d3f"));
        assert_eq!(m.trackers, ["udp://tracker.pirateface.co:6969/announce"]);
        assert!(m.web_seeds[0].ends_with("c1899de289a04d12100db370d81485cdf75e47ca/"));
        assert_eq!(Magnet::parse(&m.to_uri()).unwrap(), m);
    }

    #[test]
    fn targets() {
        assert!(matches!(
            Target::parse("Qwen/Qwen3-0.6B"),
            Ok(Target::Repo(_))
        ));
        assert!(matches!(
            Target::parse(&"A".repeat(40)),
            Ok(Target::Magnet(Magnet { v1: Some(_), .. }))
        ));
        assert!(matches!(
            Target::parse(&"b".repeat(64)),
            Ok(Target::Magnet(Magnet { v2: Some(_), .. }))
        ));
        assert!(Target::parse("magnet:?dn=x").is_err());
        assert!(Target::parse("not a thing").is_err());
    }

    #[test]
    fn base32_btih() {
        let hex = "3cde64a976b4935500d86ba090b14cd47ffebfa7";
        let b32 = data_encoding::BASE32.encode(&hex::decode(hex).unwrap());
        assert_eq!(btih_hex(&b32.to_lowercase()).as_deref(), Some(hex));
    }
}
