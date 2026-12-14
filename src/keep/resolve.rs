//! `pf keep resolve`: Pirate Face's witness record for the repo id, then its DHT pointer and the next
//! step. The DHT and the site are asked by the caller; this builds what is printed and the exit code.

use serde::Serialize;

use super::pyjson::dumps;
use super::record::{self, Entry, magnet_of};
use super::show::{self, WARNING, WITHHELD};
use super::witness::Witness;

/// A line for stdout or stderr, in the order the Python client prints them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    Out(String),
    Err(String),
}

#[derive(Debug)]
pub struct Report {
    pub lines: Vec<Line>,
    pub code: u8,
}

/// An entry as --json lists it: its fields, then its magnet.
#[derive(Debug, Serialize)]
struct Listed {
    #[serde(flatten)]
    entry: Entry,
    magnet: String,
}

#[derive(Serialize)]
struct WithheldJson<'a> {
    repo: &'a str,
    provenance: &'a str,
    witness: Option<&'a Witness>,
    withheld: bool,
}

#[derive(Serialize)]
struct ResolvedJson<'a> {
    repo: &'a str,
    provenance: &'a str,
    witness: Option<&'a Witness>,
    withheld: bool,
    seq: Option<i64>,
    warning: &'a str,
    t: &'a [Listed],
}

/// "unreachable" with no witness answer, "ok" with an entry, else "none".
pub fn provenance(w: &Result<Witness, String>) -> &'static str {
    match w {
        Err(_) => "unreachable",
        Ok(w) if w.entry.is_some() => "ok",
        Ok(_) => "none",
    }
}

fn witness_lines(repo: &str, w: &Result<Witness, String>, files: bool, lines: &mut Vec<Line>) {
    match show::witness(repo, w, files) {
        Ok(out) => lines.extend(out.into_iter().map(Line::Out)),
        Err(warning) => lines.push(Line::Err(warning)),
    }
}

/// The report for a model Pirate Face withholds (the witness lines and the withheld line, no DHT
/// lookup and no magnet), or None when it does not.
pub fn withheld(
    repo: &str,
    w: &Result<Witness, String>,
    json: bool,
    files: bool,
) -> Option<Report> {
    let shown = w.as_ref().ok().filter(|s| s.withheld)?;
    let mut lines = Vec::new();
    if json {
        let out = WithheldJson {
            repo,
            provenance: provenance(w),
            witness: Some(shown),
            withheld: true,
        };
        lines.push(Line::Out(dumps(&out)));
    } else {
        witness_lines(repo, w, files, &mut lines);
        lines.push(Line::Out(WITHHELD.into()));
    }
    Some(Report { lines, code: 1 })
}

/// The report once the DHT was asked: `found` is the newest pointer value and its seq, if any.
pub fn report(
    repo: &str,
    w: &Result<Witness, String>,
    found: Option<(i64, Vec<u8>)>,
    json: bool,
    files: bool,
    dim: bool,
) -> Report {
    let listed: Vec<Listed> = found
        .as_ref()
        .map(|(_, v)| record::entries(v, repo))
        .unwrap_or_default()
        .into_iter()
        .map(|entry| Listed {
            magnet: magnet_of(&entry),
            entry,
        })
        .collect();
    let mut lines = Vec::new();
    let code = u8::from(listed.is_empty());
    if json {
        let out = ResolvedJson {
            repo,
            provenance: provenance(w),
            witness: w.as_ref().ok(),
            withheld: false,
            seq: found.as_ref().map(|(s, _)| *s),
            warning: WARNING,
            t: &listed,
        };
        lines.push(Line::Out(dumps(&out)));
        return Report { lines, code };
    }
    witness_lines(repo, w, files, &mut lines);
    let Some(first) = listed.first() else {
        lines.push(Line::Err(format!("no pointer for {repo} on the DHT")));
        return Report { lines, code };
    };
    if provenance(w) == "ok" {
        lines.push(Line::Out(String::new()));
    }
    lines.push(Line::Out(format!("{repo}: {WARNING}")));
    for e in &listed {
        lines.push(Line::Out(String::new()));
        lines.extend(show::entry(&e.entry, dim).into_iter().map(Line::Out));
    }
    lines.extend(
        show::next_steps(repo, &first.magnet)
            .into_iter()
            .map(Line::Out),
    );
    Report { lines, code }
}
