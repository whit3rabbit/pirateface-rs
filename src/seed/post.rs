//! The last steps of a submission: the dry-run report, the terms, and what the site's answer means.

use std::path::Path;

use serde_json::Value;

use crate::error::{Error, Result};
use crate::prompt::Ask;

pub fn print_dry_run(
    body: &Value,
    data: &[u8],
    v1: &str,
    v2: Option<&str>,
    torrent_path: &Path,
    skipped: &[&str],
    api: &str,
) {
    let mut shown = body.clone();
    shown["torrent"] = Value::String(format!("<{} bytes, base64>", data.len()));
    if let Some(r) = body["readme"].as_str() {
        shown["readme"] = Value::String(format!("<README.md, {} characters>", r.chars().count()));
    }
    println!("\n==> Dry run: nothing added to a torrent client, nothing submitted");
    println!(
        "    v1 infohash  {v1}\n    v2 infohash  {}\n    torrent      {}",
        v2.unwrap_or("-"),
        torrent_path.display()
    );
    println!("    POST {api}/api/community-torrents");
    println!(
        "{}",
        serde_json::to_string_pretty(&shown).unwrap_or_default()
    );
    if !skipped.is_empty() {
        println!("    A real run asks for: {}", skipped.join(", "));
    }
}

/// The terms, before seeding starts: a torrent shared to the swarm that is never submitted is noise.
pub fn confirm_terms(
    api: &str,
    repo: &str,
    lic: &str,
    files: usize,
    out: &Path,
    ask: &dyn Ask,
) -> Result<()> {
    println!("
==> Submitting {repo} ({lic}, {files} files) to {api}. By typing yes you confirm:
    1. You have the complete files and the right to redistribute them.
    2. The repository, revision, license, checksums and evidence are accurate, and
       the files are not malware, mislabeled or tampered with. You take responsibility.
    3. Pirate Face may review, reject or remove it and respond to takedowns.
    4. BitTorrent shows your IP to peers, and the torrent has no secrets or personal info.
    5. You agree to the Terms ({api}/terms#model-torrent-submissions) and Listing policy ({api}/policy).");
    if !ask.confirm("    Type yes: ")? {
        return Err(Error::Refused(format!(
            "not submitted. Your torrent is in {}; rerun any time",
            out.display()
        )));
    }
    Ok(())
}

/// What the site's answer to the submission means, said to the user.
pub fn report_post(
    code: u16,
    answer: &Value,
    repo: &str,
    src: &Path,
    out: &Path,
    torrent_path: &Path,
    api: &str,
) -> Result<()> {
    let result = answer["status"]
        .as_str()
        .or_else(|| answer["error"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| answer.to_string());
    println!();
    match code {
        200 if result == "approved" => println!("Listed! {api}/{repo}"),
        200 if result == "pending" => println!(
            "Submitted. The repo is not on Hugging Face, so it's in the review queue: {api}/{repo} once approved."
        ),
        409 => {
            println!(
                "{}",
                crate::util::text::printable(
                    answer["error"].as_str().unwrap_or("Already submitted.")
                )
            );
            if answer["existing"]["magnet"].is_string() {
                let name = torrent_path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy();
                println!("Remove {name} from your torrent client; Pirate Face does not list it.");
                println!(
                    "Then run `pf seed {repo} {}` to seed the listed torrent with these files.",
                    src.display()
                );
                return Ok(());
            }
        }
        401 => {
            crate::account::forget_rejected_key();
            return Err(Error::Refused(format!(
                "key rejected. Get a new one at {api}/settings and rerun"
            )));
        }
        429 => return Err(Error::RateLimited(result)),
        _ => return Err(Error::Refused(format!("HTTP {code}: {result}"))),
    }
    println!("Keep seeding. Your files: {}", out.display());
    Ok(())
}
