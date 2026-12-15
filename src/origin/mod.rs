//! `pf origin`: hash local files and report where they came from (Level-1 origin: HF, ModelScope,
//! Ollama, lab). Never a safety claim. Two sources: the site's trust API, or an offline
//! trust-index.jsonl.gz with zero network calls.

mod collect;
pub mod json;
mod labels;
mod lookup;
mod probe;
mod pyfmt;

use std::collections::HashMap;

pub use collect::{Collected, Hashed, collect};
pub use json::Json;
pub use labels::origin_label;
pub use lookup::{load_index, lookup_live};

// Only `dedupe`, which is Unix-only, uses these from outside `origin`.
#[cfg(unix)]
pub(crate) use pyfmt::{os_error, os_error2, python_path};

/// One file's report line.
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub path: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub origins: Vec<Json>,
    pub origin_label: String,
}

impl Finding {
    fn to_json(&self) -> Json {
        Json::Object(vec![
            ("path".into(), Json::String(self.path.clone())),
            ("sha256".into(), Json::String(self.sha256.clone())),
            ("size_bytes".into(), Json::Number(self.size_bytes.into())),
            ("origins".into(), Json::Array(self.origins.clone())),
            (
                "origin_label".into(),
                Json::String(self.origin_label.clone()),
            ),
        ])
    }
}

/// One finding per hashed file, in path order; a digest with no rows is "No origin match".
pub fn findings(hashed: &[Hashed], origins: &HashMap<String, Vec<Json>>) -> Vec<Finding> {
    hashed
        .iter()
        .map(|h| {
            let rows = origins.get(&h.sha256).cloned().unwrap_or_default();
            Finding {
                path: h.path.to_string_lossy().into_owned(),
                sha256: h.sha256.clone(),
                size_bytes: h.size,
                origin_label: origin_label(&rows),
                origins: rows,
            }
        })
        .collect()
}

/// `--json` output, byte for byte what the Python client prints.
pub fn to_json(findings: &[Finding]) -> String {
    Json::Array(findings.iter().map(Finding::to_json).collect()).dumps_indent2()
}

/// The default output: `<path>  <origin label>` per file.
pub fn to_lines(findings: &[Finding]) -> Vec<String> {
    findings
        .iter()
        .map(|f| format!("{}  {}", f.path, f.origin_label))
        .collect()
}

/// Exit status 1 when any file has no origin or any path failed, as the Python client does.
pub fn failed(findings: &[Finding], errors: usize) -> bool {
    errors > 0 || findings.iter().any(|f| f.origins.is_empty())
}
