//! The checks and answers a submission needs: client version, Hugging Face's hashes, the licence, the
//! evidence, the terms, and what the site's answer to the POST means.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};

use super::hub;
use crate::api::SiteClient;
use crate::config::MAX_UPLOAD_BYTES;
use crate::error::{Error, Result};
use crate::hf::HfClient;
use crate::prompt::Ask;
use crate::util::patterns::COMMIT_ANY;
use crate::util::text::printable;

pub const TERMS_VERSION: &str = "2026-09-18.2";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Prompts during a submission. A dry run never asks: it records what a real run would ask for.
pub struct Answers<'a> {
    pub dry_run: bool,
    pub skipped: Vec<&'static str>,
    pub ask: &'a dyn Ask,
}

impl Answers<'_> {
    pub fn ask(&mut self, prompt: &str, what: &'static str) -> Result<Option<String>> {
        if self.dry_run {
            self.skipped.push(what);
            println!("    (dry run: a real run asks for the {what} here)");
            return Ok(None);
        }
        self.ask.line(prompt, false).map(Some)
    }
}

/// A direct listing's web seed is stored as given; only its form is checked.
pub fn check_web_seed(url: &str) -> Result<()> {
    let ok = url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str().is_some()
            && u.username().is_empty()
            && u.password().is_none()
    });
    ok.then_some(()).ok_or_else(|| {
        Error::Refused("--web-seed must be an https:// URL without a user name or password".into())
    })
}

/// Stop before any hashing when the site no longer takes submissions from this version.
pub async fn check_client_version(site: &SiteClient) -> Result<()> {
    match site.min_client_version().await {
        Some(min) if crate::api::older(VERSION, &min) => Err(Error::Refused(format!(
            "this is pirateface {VERSION}; Pirate Face now needs {min} or newer to submit. Upgrade with: cargo install pirateface"
        ))),
        _ => Ok(()),
    }
}

pub fn torrent_size_or_fail(data: &[u8]) -> Result<()> {
    if data.len() > MAX_UPLOAD_BYTES {
        return Err(Error::Refused(format!(
            "the .torrent is {} bytes, over the site's {MAX_UPLOAD_BYTES}-byte upload limit",
            data.len()
        )));
    }
    Ok(())
}

#[derive(Debug)]
pub struct HfCheck {
    /// "n of the m" when at least one LFS file matches and none differs.
    pub matched: Option<String>,
    pub revision: Option<String>,
    pub license: String,
}

/// Compare the local sha256s with Hugging Face's LFS hashes. A full match lists the model at once;
/// otherwise it goes to manual review and needs the commit the copy came from.
pub async fn check_hugging_face(
    hf: &HfClient,
    repo: &str,
    revision: Option<String>,
    license: Option<&str>,
    sums: &BTreeMap<String, String>,
    licenses: &Value,
    answers: &mut Answers<'_>,
) -> Result<HfCheck> {
    println!("==> Checking against huggingface.co/{repo}");
    let (mut matched, mut commit, mut hf_license) = (None, None, "-".to_owned());
    match hub::model(hf, repo, revision.as_deref()).await {
        Ok(m) => {
            if m.private || m.gated {
                return Err(Error::Refused(format!(
                    "{repo} is {} on Hugging Face; refusing to submit it",
                    if m.private { "private" } else { "gated" }
                )));
            }
            let lfs: BTreeMap<&String, &String> = m
                .files
                .iter()
                .filter(|(_, (_, l))| *l)
                .map(|(p, (h, _))| (p, h))
                .collect();
            let bad: Vec<&&String> = lfs
                .iter()
                .filter(|(p, h)| sums.get(**p).is_some_and(|s| s != **h))
                .map(|(p, _)| p)
                .collect();
            let missing: Vec<&&String> = lfs.keys().filter(|p| !sums.contains_key(**p)).collect();
            hf_license = hub::license_id(&m.card, licenses);
            let n = lfs.len() - bad.len() - missing.len();
            println!(
                "    revision {}: {n}/{} LFS files match, license {}",
                m.commit,
                lfs.len(),
                printable(&hf_license)
            );
            bad.iter()
                .for_each(|p| println!("    MISMATCH  {}", printable(p)));
            missing
                .iter()
                .for_each(|p| println!("    not in torrent  {}", printable(p)));
            if n > 0 && bad.is_empty() {
                matched = Some(format!("{n} of the {}", lfs.len()));
            }
            commit = Some(m.commit);
        }
        Err(e) => println!(
            "    could not read it from Hugging Face ({}); the review team will check by hand",
            printable(&e.to_string())
        ),
    }
    if hf_license == "-"
        && let Some(l) = license
    {
        hf_license = l.to_owned();
    }
    let mut revision = revision;
    if matched.is_some() {
        revision = commit;
    } else if revision.is_none() {
        println!("    Hashes don't match Hugging Face, so it goes to manual review.");
        revision = answers.ask(
            "    Commit ID your copy came from (40 characters): ",
            "revision",
        )?;
    }
    if revision.as_deref().is_some_and(|r| !COMMIT_ANY.is_match(r)) {
        return Err(Error::Refused(
            "need the full 40-character commit ID; rerun with --revision".into(),
        ));
    }
    Ok(HfCheck {
        matched,
        revision,
        license: hf_license,
    })
}

/// The site licence id to submit under; stops when it is not listed or its required file is missing.
pub fn choose_license(
    repo: &str,
    hf_license: &str,
    sums: &BTreeMap<String, String>,
    licenses: &Value,
    answers: &mut Answers<'_>,
    api: &str,
) -> Result<Option<String>> {
    let ids = hub::license_ids(licenses);
    let approved = hub::approved_license(repo, licenses);
    let lic = if !approved.is_empty() && ["-", "other", approved.as_str()].contains(&hf_license) {
        // Approved one by one: no licence on Hugging Face, or "other" for a listed one, takes the approved one.
        let take = hf_license == "-" || (hf_license == "other" && ids.contains(&approved));
        Some(if take {
            approved
        } else {
            hf_license.to_owned()
        })
    } else if ids.iter().any(|i| i == hf_license) {
        Some(hf_license.to_owned())
    } else if hf_license == "-" {
        let lic = answers.ask(&format!("    License ({}): ", ids.join(", ")), "license")?;
        if lic.as_ref().is_some_and(|l| !ids.contains(l)) {
            return Err(Error::Refused(format!(
                "Pirate Face lists only the licenses at {api}/policy"
            )));
        }
        lic
    } else {
        return Err(Error::Refused(format!(
            "license is {hf_license}; Pirate Face lists only the licenses at {api}/policy"
        )));
    };
    if let Some(need) = lic.as_deref().and_then(|l| hub::required_file(l, licenses)) {
        let l = lic.as_deref().unwrap_or_default();
        match sums.get(&need) {
            None => {
                return Err(Error::Refused(format!(
                    "the {l} license requires {need} in the torrent; download it into the model folder and rerun"
                )));
            }
            Some(s) if s == EMPTY_SHA256 => {
                return Err(Error::Refused(format!(
                    "the {l} license requires {need} in the torrent, but it is empty; download it into the model folder and rerun"
                )));
            }
            _ => {}
        }
    }
    Ok(lic)
}

pub fn evidence_for(
    repo: &str,
    revision: Option<&str>,
    lic: Option<&str>,
    check: Option<&str>,
    direct: bool,
    command: &str,
    answers: &mut Answers<'_>,
) -> Result<Option<String>> {
    let (rev, lic) = (revision.unwrap_or("?"), lic.unwrap_or("?"));
    if let Some(m) = check {
        return Ok(Some(format!(
            "Source: https://huggingface.co/{repo} at revision {rev}. License per model card: {lic}. {m} Hugging Face LFS files at that revision are in this torrent, and their SHA-256 hashes match the local copy (checked by {command})."
        )));
    }
    if direct {
        return Ok(Some(format!(
            "Direct listing: submitted directly to Pirate Face (not on Hugging Face). License: {lic}."
        )));
    }
    println!(
        "    Where did this copy come from? Links, license proof, and why it's gone from Hugging Face if it is."
    );
    let e = answers.ask("    Evidence: ", "evidence")?;
    if e.as_ref().is_some_and(|e| e.chars().count() < 30) {
        return Err(Error::Refused(
            "evidence needs at least 30 characters".into(),
        ));
    }
    Ok(e)
}

pub struct BodyParts<'a> {
    pub repo: &'a str,
    pub revision: Option<&'a str>,
    pub license: Option<&'a str>,
    pub evidence: Option<&'a str>,
    pub sums: &'a BTreeMap<String, String>,
    pub data: &'a [u8],
    pub magnet: String,
    pub readme: &'a Path,
    pub web_seed: Option<&'a str>,
}

/// The POST /api/community-torrents body.
pub fn request_body(p: BodyParts<'_>) -> Result<Value> {
    torrent_size_or_fail(p.data)?;
    let manifest: Vec<Value> = p
        .sums
        .iter()
        .map(|(path, h)| json!({"path": path, "sha256": h}))
        .collect();
    let mut body = json!({
        "repoId": p.repo, "revision": p.revision, "magnet": p.magnet, "license": p.license,
        "evidence": p.evidence, "manifest": manifest, "torrent": data_encoding::BASE64.encode(p.data),
        "submissionTermsVersion": TERMS_VERSION, "redistributionConfirmed": true, "accuracyConfirmed": true,
        "reviewAcknowledged": true, "privacyAcknowledged": true, "termsAccepted": true,
    });
    // README.md is the model card the site shows for models not on Hugging Face (sent as is).
    if std::fs::metadata(p.readme).is_ok_and(|m| m.is_file() && m.len() <= 200_000)
        && let Ok(text) = String::from_utf8(std::fs::read(p.readme).unwrap_or_default())
    {
        body["readme"] = Value::String(text);
    }
    if let Some(w) = p.web_seed {
        body["webSeed"] = Value::String(w.into());
    }
    Ok(body)
}
