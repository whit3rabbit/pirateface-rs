//! Origin label rendering for `pf origin`: one entry per (source, repo_or_tag).

use std::collections::HashSet;

use super::json::Json;
use crate::util::text::printable;

const SOURCES: [(&str, &str); 4] = [
    ("hf", "HF"),
    ("modelscope", "ModelScope"),
    ("ollama", "Ollama"),
    ("lab", "Lab"),
];

/// e.g. "HF Qwen/Qwen3-8B + ModelScope Qwen/Qwen3-8B", or "No origin match". Sources print in a fixed
/// order (HF first) whatever order the site sent the rows in.
pub fn origin_label(rows: &[Json]) -> String {
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    let mut labeled = Vec::new();
    for (source, label) in SOURCES {
        for row in rows {
            let matches = row
                .get("source")
                .and_then(Json::as_str)
                .is_some_and(|s| s.to_lowercase() == source);
            if !matches {
                continue;
            }
            let Some(repo) = row.get("repo_or_tag").and_then(Json::as_str) else {
                continue;
            };
            if repo.is_empty() || !seen.insert((source, repo)) {
                continue;
            }
            labeled.push(format!("{label} {}", printable(repo)));
        }
    }
    if labeled.is_empty() {
        "No origin match".into()
    } else {
        labeled.join(" + ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(s: &str) -> Vec<Json> {
        match serde_json::from_str(s).expect("json") {
            Json::Array(a) => a,
            _ => panic!("array"),
        }
    }

    #[test]
    fn ordered_and_deduplicated() {
        let r = rows(
            r#"[{"source":"Lab","repo_or_tag":"x"},{"source":"modelscope","repo_or_tag":"Q/M"},
                {"source":"HF","repo_or_tag":"Q/M"},{"source":"hf","repo_or_tag":"Q/M"},
                {"source":"hf","repo_or_tag":""},{"source":"hf","repo_or_tag":5},{"source":"other","repo_or_tag":"y"}]"#,
        );
        assert_eq!(origin_label(&r), "HF Q/M + ModelScope Q/M + Lab x");
    }

    #[test]
    fn no_match() {
        assert_eq!(origin_label(&[]), "No origin match");
        assert_eq!(origin_label(&rows(r#"[{"source":5}]"#)), "No origin match");
    }
}
