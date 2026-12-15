//! One leased job as the site sends it, the checks a saved or leased job must pass before anything
//! indexes it, and the few Python-style renderings the messages need (type names, reprs, GB).

use serde_json::Value;

use crate::origin::json::{Json, python_float_repr};
use crate::util::paths::packing_name;
use crate::util::skip::is_skipped_path;

/// A leased job. `raw` is the site's object as sent: the lease checkpoint saves it unchanged.
#[derive(Debug, Clone)]
pub struct Job {
    pub lease_id: String,
    pub repo_id: String,
    pub revision: String,
    pub files: Vec<JobFile>,
    pub raw: Value,
}

#[derive(Debug, Clone)]
pub struct JobFile {
    pub path: String,
    /// None when the lease does not say: refused as oversize, never guessed.
    pub size: Option<u64>,
    /// The LFS sha256 as sent (null or absent: nothing to compare).
    pub sha256: Value,
}

impl JobFile {
    /// The sha256 to compare against, when the lease gives one.
    pub fn expected_sha(&self) -> Option<&Value> {
        match &self.sha256 {
            Value::Null | Value::Bool(false) => None,
            Value::String(s) if s.is_empty() => None,
            other => Some(other),
        }
    }
}

/// The Python name of a JSON value's type, for messages that say what was found instead.
pub fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_i64() || n.is_u64() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn py_str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python's repr() of a JSON value parsed with its key order kept (`origin::Json`), so "Not listed
/// (unexpected 200 body): {...}" reads the same as the Python client's dict.
pub fn py_repr_json(v: &Json) -> String {
    match v {
        Json::Null => "None".into(),
        Json::Bool(true) => "True".into(),
        Json::Bool(false) => "False".into(),
        Json::Number(n) => match n.as_f64().filter(|_| n.is_f64()) {
            Some(f) => python_float_repr(f),
            None => n.to_string(),
        },
        Json::String(s) => py_str_repr(s),
        Json::Array(a) => format!(
            "[{}]",
            a.iter().map(py_repr_json).collect::<Vec<_>>().join(", ")
        ),
        Json::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{}: {}", py_str_repr(k), py_repr_json(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// `py_repr_json` of a serde_json value. Its objects have already lost the sender's key order (they
/// come out sorted), so use `py_repr_json` on the raw body when the order shows.
pub fn py_repr(v: &Value) -> String {
    serde_json::from_value::<Json>(v.clone()).map_or_else(|_| v.to_string(), |j| py_repr_json(&j))
}

/// Python's str() of a value: a string as itself, anything else as its repr.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => py_repr(other),
    }
}

/// The site's error text, or `default`. A body is JSON the site chose, so it may not be an object.
pub fn said(answer: Option<&Value>, default: &str) -> String {
    match answer {
        // The site's own words are printed: escape anything that would drive the terminal.
        Some(Value::Object(o)) => o.get("error").map_or_else(
            || default.to_owned(),
            |v| crate::util::text::printable(&py_str(v)).into_owned(),
        ),
        _ => default.to_owned(),
    }
}

/// Python truthiness of a JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => false,
        Value::Bool(true) => true,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// A byte count as decimal GB with two decimals (the work progress unit).
pub fn gb(n: u64) -> String {
    format!("{:.2} GB", n as f64 / 1e9)
}

/// One fact per line, labels aligned (the Python client's `ui.aligned`, on stdout).
pub fn aligned(rows: &[(&str, String)]) {
    let width = rows.iter().map(|(l, _)| l.len()).max().unwrap_or(0);
    for (label, value) in rows {
        println!("    {label:<width$}  {value}");
    }
}

/// What is wrong with a job object, or None when it has every field the worker indexes. A size may be
/// absent or null (the lease does not say: refused as oversize later); any other size must be a whole
/// number of bytes, because a string, a bool or a float is not one even where it would sum.
pub fn job_problem(job: &Value) -> Option<String> {
    let Value::Object(j) = job else {
        return Some("job is missing or not an object".into());
    };
    if !j
        .get("leaseId")
        .and_then(Value::as_str)
        .is_some_and(|l| !l.is_empty())
    {
        return Some("job.leaseId is missing or not a string".into());
    }
    let Some(rev) = j.get("revision").and_then(Value::as_str) else {
        return Some("job.revision is missing or not a string".into());
    };
    if crate::util::patterns::commit_id(rev).is_none() {
        return Some("job.revision is not a 40-character commit ID".into());
    }
    let Some(repo) = j.get("repoId").and_then(Value::as_str) else {
        return Some("job.repoId is missing or not a string".into());
    };
    // Stricter than Python's owner/name split: the id goes unencoded into Hugging Face URLs.
    if !crate::util::patterns::is_repo(repo) {
        return Some("job.repoId is not an owner/name pair".into());
    }
    let Some(files) = j.get("files").and_then(Value::as_array) else {
        return Some("job.files is missing or not a list".into());
    };
    for (i, item) in files.iter().enumerate() {
        let Value::Object(f) = item else {
            return Some(format!(
                "job.files[{i}] is {}, not an object",
                py_type(item)
            ));
        };
        if !f.get("path").is_some_and(Value::is_string) {
            return Some(format!("job.files[{i}].path is missing or not a string"));
        }
        match f.get("size") {
            None | Some(Value::Null) => {}
            Some(s) if s.is_u64() => {}
            Some(s) => {
                return Some(format!(
                    "job.files[{i}].size is {}, not a whole number of bytes",
                    py_type(s)
                ));
            }
        }
    }
    None
}

impl Job {
    /// The job, once `job_problem` finds nothing wrong with it.
    pub fn parse(raw: &Value) -> Result<Job, String> {
        if let Some(problem) = job_problem(raw) {
            return Err(problem);
        }
        let s = |k: &str| raw[k].as_str().unwrap_or_default().to_owned();
        let files = raw["files"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|f| JobFile {
                        path: f["path"].as_str().unwrap_or_default().to_owned(),
                        size: f.get("size").and_then(Value::as_u64),
                        sha256: f.get("sha256").cloned().unwrap_or(Value::Null),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Job {
            lease_id: s("leaseId"),
            repo_id: s("repoId"),
            revision: s("revision"),
            files,
            raw: raw.clone(),
        })
    }

    /// The job without the paths every pf torrent leaves out (dotfiles, keys, partial downloads), and
    /// how many it dropped. A rescue torrent then lists the same files `pf submit` would (upstream #413).
    /// `raw` keeps every file: a resumed lease is filtered again.
    pub fn without_skipped(mut self) -> (Job, usize) {
        let before = self.files.len();
        self.files.retain(|f| !is_skipped_path(&f.path));
        let dropped = before - self.files.len();
        (self, dropped)
    }

    /// The job's files in torrent order (bytewise per path component).
    pub fn sorted_files(&self) -> Vec<JobFile> {
        let mut files = self.files.clone();
        files.sort_by(|a, b| {
            a.path
                .split('/')
                .map(str::as_bytes)
                .cmp(b.path.split('/').map(str::as_bytes))
        });
        files
    }

    /// The torrent's root name: `<org>--<repo>@<commit_12>` (Packing Standard v1.1, upstream #417). The
    /// revision is a checked commit id: `job_problem` refuses a job without one.
    pub fn torrent_name(&self) -> String {
        packing_name(&self.repo_id, &self.revision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn repr_matches_python() {
        // repr(json.loads(body)): the keys in the order sent, Python's float repr.
        let body = r#"{"ok": false, "status": "x'y", "n": [1, null, true, 1e16, 2.5]}"#;
        let v: Json = serde_json::from_str(body).expect("json");
        assert_eq!(
            py_repr_json(&v),
            r#"{'ok': False, 'status': "x'y", 'n': [1, None, True, 1e+16, 2.5]}"#
        );
        assert_eq!(said(Some(&json!({"error": "busy"})), "d"), "busy");
        assert_eq!(said(Some(&json!(["x"])), "d"), "d");
        assert_eq!(said(None, "d"), "d");
        assert_eq!(
            said(Some(&json!({"error": "a\u{1b}[2Jb"})), "d"),
            "a\\x1b[2Jb"
        );
    }

    #[test]
    fn problems_name_the_field() {
        let rev = "0123456789abcdef0123456789abcdef01234567";
        let ok = json!({"leaseId": "l", "repoId": "a/b", "revision": rev, "files": [{"path": "x", "size": null}]});
        assert!(job_problem(&ok).is_none());
        let bad = json!({"leaseId": "l", "repoId": "a/b", "revision": rev, "files": [{"path": "x", "size": 1.5}]});
        assert_eq!(
            job_problem(&bad).as_deref(),
            Some("job.files[0].size is float, not a whole number of bytes")
        );
        for bad_rev in ["", "main", "0123", "../etc"] {
            let bad = json!({"leaseId": "l", "repoId": "a/b", "revision": bad_rev, "files": []});
            assert_eq!(
                job_problem(&bad).as_deref(),
                Some("job.revision is not a 40-character commit ID"),
                "{bad_rev}"
            );
        }
        let empty_lease = json!({"leaseId": "", "repoId": "a/b", "revision": rev, "files": []});
        assert!(job_problem(&empty_lease).is_some());
        for repo in ["ab", "a/..", "a\\b/c", "/abs/x"] {
            let bad = json!({"leaseId": "l", "repoId": repo, "revision": rev, "files": []});
            assert_eq!(
                job_problem(&bad).as_deref(),
                Some("job.repoId is not an owner/name pair"),
                "{repo}"
            );
        }
    }
}
