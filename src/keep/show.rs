//! The text `pf keep resolve` prints, as the Python client prints it. Pure functions of their input so
//! the CLI only decides where each line goes.

use serde_json::Value;

use super::record::{Entry, magnet_of};
use super::witness::{Witness, py_str};

/// Shown before the entries: nothing here is vouched for.
pub const WARNING: &str =
    "pointer from the DHT; anyone can write it; your download is checked against this infohash";
pub const WITHHELD: &str = "Pirate Face withholds this model.";

/// Decimal sizes as the Python client's `ui._mb` writes them.
pub fn mb(n: f64) -> String {
    if n >= 1e9 {
        format!("{:.1} GB", n / 1e9)
    } else if n >= 1e5 {
        format!("{:.1} MB", n / 1e6)
    } else {
        format!("{:.1} kB", n / 1e3)
    }
}

fn first_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Text from the DHT or the site, safe to print on a terminal. Anyone can write a pointer, so its
/// name and note may carry newlines (a fake "magnet" line), ANSI escapes or bidi overrides; each such
/// character is shown as `\u{..}` instead. `--json` needs none of this: JSON escapes control
/// characters itself.
pub fn printable(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let bidi = matches!(
            c,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        );
        if c.is_control() || bidi {
            out.push_str(&format!("\\u{{{:x}}}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out
}

/// Python counts bools as ints (True == 1).
fn as_int(v: &Value) -> Option<i128> {
    match v {
        Value::Bool(b) => Some(i128::from(*b)),
        Value::Number(n) => n.as_i64().map(i128::from).or(n.as_u64().map(i128::from)),
        _ => None,
    }
}

/// The witness lines for stdout, or the warning for stderr when there is nothing to show.
pub fn witness(
    repo: &str,
    w: &Result<Witness, String>,
    files: bool,
) -> Result<Vec<String>, String> {
    let w = match w {
        Err(why) => {
            return Err(format!(
                "warning: could not get provenance from Pirate Face ({why}); continuing without it"
            ));
        }
        Ok(w) => w,
    };
    let Some(e) = &w.entry else {
        return Err(format!(
            "warning: Pirate Face has no provenance record for {repo}"
        ));
    };
    let sizes: Vec<Option<&Value>> = w.files.iter().map(|f| f.get("size")).collect();
    let known: i128 = sizes.iter().flatten().filter_map(|v| as_int(v)).sum();
    let missing = sizes.iter().any(|s| matches!(s, None | Some(Value::Null)));
    let some = if w.files_truncated { "at least " } else { "" };
    let plural = if sizes.len() == 1 { "" } else { "s" };
    let count = format!("{some}{} file{plural}", sizes.len());
    let at_least = if w.files_truncated || missing {
        "at least "
    } else {
        ""
    };
    let total = format!("{at_least}{}", mb(known as f64));
    let mut facts = vec![format!(
        "revision {}",
        printable(&first_chars(&py_str(e.get("revision")), 7))
    )];
    if !sizes.is_empty() {
        facts.extend([count, total]);
    }
    let by = match e.get("repoId") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => repo.to_owned(),
    };
    let by = printable(by.split('/').next().unwrap_or_default());
    let mut out = vec![
        format!("Published by {by} on Hugging Face"),
        format!(
            "Witnessed by Pirate Face on {} ({})",
            printable(&first_chars(&py_str(e.get("witnessedAt")), 10)),
            facts.join(", ")
        ),
    ];
    if files {
        for f in &w.files {
            let n = match f.get("size") {
                None | Some(Value::Null) => "?".to_owned(),
                Some(v) => printable(&py_str(Some(v))),
            };
            let sha = f
                .get("sha256")
                .map_or("-".to_owned(), |v| printable(&py_str(Some(v))));
            let path = printable(&py_str(f.get("path")));
            out.push(format!("    {sha}  {n:>12}  {path}"));
        }
        if w.files_truncated {
            out.push("    (list truncated)".into());
        }
    }
    Ok(out)
}

/// Unix seconds as "YYYY-MM-DD HH:MM UTC" (days to civil date, proleptic Gregorian).
pub fn utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60
    )
}

/// One entry's facts, labels aligned (and dimmed on a terminal), as `ui.aligned` prints them.
pub fn entry(e: &Entry, dim: bool) -> Vec<String> {
    let rows: Vec<(&str, String)> = [
        ("name", e.n.as_deref().map(printable)),
        ("size", e.sz.map(|s| mb(s as f64))),
        ("files", e.f.map(|f| f.to_string())),
        ("published", e.at.map(utc)),
        ("note", e.note.as_deref().map(printable)),
        ("magnet", Some(magnet_of(e))),
    ]
    .into_iter()
    .filter_map(|(l, v)| Some((l, v?)))
    .collect();
    let width = rows.iter().map(|(l, _)| l.len()).max().unwrap_or(0);
    rows.into_iter()
        .map(|(label, value)| {
            let label = format!("{label:<width$}");
            let label = if dim {
                format!("\x1b[2m{label}\x1b[0m")
            } else {
                label
            };
            format!("    {label}  {value}")
        })
        .collect()
}

/// The closing hint: how to fetch the first entry and keep it findable.
pub fn next_steps(repo: &str, magnet: &str) -> Vec<String> {
    vec![
        "\nto fetch it and keep it findable:".into(),
        format!("    pf download \"{magnet}\""),
        format!("    pf seed \"{magnet}\" FOLDER"),
        format!("    pf keep publish \"{magnet}\" --repo {repo}"),
    ]
}
