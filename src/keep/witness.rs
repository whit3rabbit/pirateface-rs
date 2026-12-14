//! Pirate Face's witness record for a repo id (`/api/provenance`): who published it on Hugging Face,
//! when Pirate Face saw it, and the files it saw.

use serde::Serialize;
use serde_json::Value;

use crate::api::SiteClient;

const WITNESS_TIMEOUT: u64 = 10;
const BODY_LIMIT: usize = 16 << 20;

/// The site's answer about a repo id. Field order is the Python client's --json key order.
#[derive(Debug, Clone, Serialize)]
pub struct Witness {
    /// Its newest witness entry for this repo, as the site sent it.
    pub entry: Option<Value>,
    pub files: Vec<Value>,
    #[serde(rename = "filesTruncated")]
    pub files_truncated: bool,
    pub withheld: bool,
}

/// Python's str() of a JSON value, for the few places the site's fields are printed or compared.
pub fn py_str(v: Option<&Value>) -> String {
    match v {
        None => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) => "None".into(),
        Some(Value::Bool(true)) => "True".into(),
        Some(Value::Bool(false)) => "False".into(),
        Some(other) => other.to_string(),
    }
}

/// The witness for a normalized repo id, or a short reason there is none: no answer, an error status
/// (400 for a bad id), or a body that is not an answer about this repo.
pub async fn witness(site: &SiteClient, repo: &str) -> Result<Witness, String> {
    let mut url = url::Url::parse(&format!("{}/api/provenance", site.base()))
        .map_err(|_| format!("no answer from {}", site.base()))?;
    url.query_pairs_mut()
        .append_pair("repo", repo)
        .append_pair("limit", "1");
    let (status, body) = site
        .get(url.as_str(), WITNESS_TIMEOUT, BODY_LIMIT, None)
        .await
        .map_err(|_| format!("no answer from {}", site.base()))?;
    if status.as_u16() >= 400 {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    let answer: Value =
        serde_json::from_slice(&body).map_err(|_| "the answer is not JSON".to_owned())?;
    let about = |v: &Value| py_str(v.get("repo")).to_lowercase() == repo;
    let Some(obj) = answer.as_object().filter(|_| about(&answer)) else {
        return Err("the answer is not about this repo".into());
    };
    let list = |k: &str| match obj.get(k) {
        Some(Value::Array(a)) => a.clone(),
        _ => Vec::new(),
    };
    let entry = list("entries")
        .into_iter()
        .find(|e| e.is_object() && py_str(e.get("repoId")).to_lowercase() == repo);
    Ok(Witness {
        entry,
        files: list("files").into_iter().filter(Value::is_object).collect(),
        files_truncated: obj.get("filesTruncated") == Some(&Value::Bool(true)),
        withheld: obj.get("withheld") == Some(&Value::Bool(true)),
    })
}
