//! What Hugging Face says about a repo (commit, licence, fingerprints), and the site's licence list.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::api::SiteClient;
use crate::error::{Error, Result};
use crate::hf::{HfClient, InfoAnswer};

pub struct HubModel {
    pub commit: String,
    pub card: Value,
    /// path -> (fingerprint, is LFS). Hidden paths (any part starting with ".") are left out.
    pub files: BTreeMap<String, (String, bool)>,
    pub gated: bool,
    pub private: bool,
}

fn hidden(path: &str) -> bool {
    path.split('/').any(|p| p.starts_with('.'))
}

/// The repo at `revision` (default main), or an error when Hugging Face cannot say.
pub async fn model(hf: &HfClient, repo: &str, revision: Option<&str>) -> Result<HubModel> {
    let info = match hf.model_info(repo, revision, true).await? {
        InfoAnswer::Found(i) => i,
        InfoAnswer::RepoMissing => {
            return Err(Error::NotFound(format!("{repo} is not on Hugging Face")));
        }
        InfoAnswer::RevisionMissing(r) => {
            return Err(Error::NotFound(format!("{repo} has no revision {r}")));
        }
        InfoAnswer::AuthFailed(m) => return Err(Error::Invalid(m)),
    };
    let files = info
        .siblings
        .iter()
        .filter(|s| !hidden(&s.rfilename))
        .filter_map(|s| match (&s.lfs, &s.blob_id) {
            (Some(l), _) => Some((s.rfilename.clone(), (l.sha256.to_lowercase(), true))),
            (None, Some(b)) => Some((s.rfilename.clone(), (b.to_lowercase(), false))),
            _ => None,
        })
        .collect();
    Ok(HubModel {
        commit: info.sha.clone(),
        card: info.card_data.clone().unwrap_or(Value::Null),
        files,
        gated: info.is_gated(),
        private: info.private,
    })
}

/// Why the repo must not be packaged, seeded or submitted (private or gated), or None when it is
/// public or absent from Hugging Face (`RepoMissing`). Fails closed on auth errors, outages, or
/// unreadable answers, and falls back to the repo's default branch if a caller-supplied `revision`
/// is missing so a bogus `--revision` cannot bypass the check.
pub async fn gate_problem(hf: &HfClient, repo: &str, revision: Option<&str>) -> Option<String> {
    let ans = match hf.model_info(repo, revision, true).await {
        Ok(InfoAnswer::RevisionMissing(_)) if revision.is_some() => {
            hf.model_info(repo, None, true).await
        }
        other => other,
    };
    match ans {
        Ok(InfoAnswer::Found(info)) => {
            if info.private {
                Some(format!("{repo} is private on Hugging Face"))
            } else if info.is_gated() {
                Some(format!("{repo} is gated on Hugging Face"))
            } else {
                None
            }
        }
        Ok(InfoAnswer::RepoMissing | InfoAnswer::RevisionMissing(_)) => None,
        Ok(InfoAnswer::AuthFailed(msg)) => {
            Some(format!("could not verify {repo} on Hugging Face ({msg})"))
        }
        Err(e) => Some(format!(
            "could not verify {repo} is public on Hugging Face ({e})"
        )),
    }
}

/// What is wrong with the licence body's shape, or None. A shape change on the site names the field.
pub fn license_problem(l: &Value) -> Option<String> {
    let Some(list) = l.get("licenses").and_then(Value::as_array) else {
        return Some("licenses is not a list".into());
    };
    for (i, item) in list.iter().enumerate() {
        let w = format!("licenses[{i}]");
        if !item["id"].is_string() {
            return Some(format!("{w} has no string id"));
        }
        if !item["hfNames"]
            .as_array()
            .is_some_and(|a| a.iter().all(Value::is_string))
        {
            return Some(format!("{w} has hfNames that are not a list of strings"));
        }
        match item.get("requiredFile") {
            None => return Some(format!("{w} has no requiredFile")),
            Some(Value::String(_) | Value::Null) => {}
            Some(_) => {
                return Some(format!(
                    "{w} has a requiredFile that is not a string or null"
                ));
            }
        }
    }
    let Some(rows) = l.get("repoLicenses").and_then(Value::as_array) else {
        return Some("repoLicenses is not a list".into());
    };
    rows.iter()
        .position(|r| !(r["repoId"].is_string() && r["license"].is_string()))
        .map(|i| format!("repoLicenses[{i}] has no string repoId and license"))
}

pub async fn licenses_or_fail(site: &SiteClient) -> Result<Value> {
    let fail = |why: String| {
        Error::Refused(format!(
            "could not read the license list from {}/api/licenses ({why})",
            site.base()
        ))
    };
    let l = site.licenses().await.map_err(|e| fail(e.to_string()))?;
    match license_problem(&l) {
        Some(p) => Err(fail(p)),
        None => Ok(l),
    }
}

pub fn license_ids(l: &Value) -> Vec<String> {
    l["licenses"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x["id"].as_str().map(str::to_owned))
        .collect()
}

/// The card's licence as a site licence id, else the card's first licence, else "-".
pub fn license_id(card: &Value, l: &Value) -> String {
    let norm = |v: &Value| match v {
        Value::String(s) => Some(s.trim().to_lowercase()),
        Value::Null => None,
        other => Some(other.to_string().trim().to_lowercase()),
    };
    let mut found: Vec<String> = match &card["license"] {
        Value::Array(a) => a.iter().filter_map(norm).collect(),
        v => norm(v).into_iter().collect(),
    };
    found.retain(|s| !s.is_empty());
    // Hugging Face tags custom licences "other" and names them in license_name.
    let name = card["license_name"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let named = l["licenses"].as_array().into_iter().flatten().find(|x| {
        x["hfNames"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|n| n.as_str() == Some(name.as_str()))
    });
    if found.iter().any(|f| f == "other")
        && let Some(id) = named.and_then(|x| x["id"].as_str())
    {
        found.push(id.to_owned());
    }
    license_ids(l)
        .into_iter()
        .find(|id| found.contains(id))
        .or_else(|| found.first().cloned())
        .unwrap_or_else(|| "-".into())
}

/// The licence of a repo the site approved one by one, else "".
pub fn approved_license(repo: &str, l: &Value) -> String {
    l["repoLicenses"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| {
            r["repoId"]
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(repo))
        })
        .and_then(|r| r["license"].as_str())
        .unwrap_or_default()
        .to_owned()
}

pub fn required_file(license: &str, l: &Value) -> Option<String> {
    l["licenses"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|x| x["id"].as_str() == Some(license))
        .and_then(|x| x["requiredFile"].as_str().map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lic() -> Value {
        json!({"licenses": [
            {"id": "apache-2.0", "hfNames": ["apache-2.0"], "requiredFile": null},
            {"id": "llama3", "hfNames": ["llama3", "llama 3 community license"], "requiredFile": "LICENSE"}],
            "repoLicenses": [{"repoId": "Org/Special", "license": "llama3"}]})
    }

    #[test]
    fn license_mapping() {
        let l = lic();
        assert!(license_problem(&l).is_none());
        assert_eq!(
            license_id(&json!({"license": "Apache-2.0"}), &l),
            "apache-2.0"
        );
        assert_eq!(
            license_id(
                &json!({"license": "other", "license_name": "Llama 3 Community License"}),
                &l
            ),
            "llama3"
        );
        assert_eq!(license_id(&json!({"license": ["mit"]}), &l), "mit");
        assert_eq!(license_id(&json!({}), &l), "-");
        assert_eq!(approved_license("org/special", &l), "llama3");
        assert_eq!(required_file("llama3", &l).as_deref(), Some("LICENSE"));
        assert!(
            license_problem(&json!({"licenses": [{"id": "x", "hfNames": []}], "repoLicenses": []}))
                .unwrap()
                .contains("requiredFile")
        );
    }
}
