//! BEP 52 `file tree` validation for v2 / hybrid torrents.

use crate::bencode::Value;
use crate::error::{Error, Result};
use crate::util::paths::listing_problems;
use crate::util::text::printable;

fn walk_tree(
    node: &Value,
    parts: &mut Vec<String>,
    paths: &mut Vec<String>,
    name_shown: &str,
) -> Result<()> {
    let dict = node
        .as_dict()
        .ok_or_else(|| Error::Unsafe(format!("{name_shown}: bad v2 file tree")))?;
    if dict.is_empty() {
        return Err(Error::Unsafe(format!(
            "{name_shown}: empty directory in v2 file tree"
        )));
    }
    if let Some(leaf_val) = dict.get(b"".as_slice()) {
        if parts.is_empty() {
            return Err(Error::Unsafe(format!(
                "{name_shown}: a file in the v2 tree has no path"
            )));
        }
        if dict.len() > 1 {
            let p = printable(&parts.join("/")).into_owned();
            return Err(Error::Unsafe(format!(
                "{name_shown}: {p} is both a file and a folder"
            )));
        }
        let leaf = leaf_val
            .as_dict()
            .ok_or_else(|| Error::Unsafe(format!("{name_shown}: bad v2 file entry")))?;
        let path = parts.join("/");
        if leaf
            .get(b"attr".as_slice())
            .and_then(Value::as_bytes)
            .is_some_and(|a| a.contains(&b'l'))
        {
            return Err(Error::Unsafe(format!(
                "{name_shown}: refusing {}: a symlink",
                printable(&path)
            )));
        }
        let len = leaf
            .get(b"length".as_slice())
            .and_then(Value::as_int)
            .filter(|&n| n >= 0)
            .ok_or_else(|| {
                Error::Unreadable(format!("{name_shown}: a v2 file has no valid length"))
            })?;
        if len > 0
            && let Some(root) = leaf.get(b"pieces root".as_slice())
            && root.as_bytes().is_none_or(|b| b.len() != 32)
        {
            return Err(Error::Unreadable(format!(
                "{name_shown}: invalid v2 pieces root for {}",
                printable(&path)
            )));
        }
        paths.push(path);
        return Ok(());
    }
    for (k, child) in dict {
        let seg = std::str::from_utf8(k)
            .map_err(|_| Error::Unsafe(format!("{name_shown}: v2 path is not UTF-8")))?;
        if seg.contains('/') {
            return Err(Error::Unsafe(format!(
                "{name_shown}: refusing {}: leaves its folder",
                printable(seg)
            )));
        }
        parts.push(seg.to_owned());
        walk_tree(child, parts, paths, name_shown)?;
        parts.pop();
    }
    Ok(())
}

/// Validate every path, attribute, length and pieces root in a BEP 52 `file tree`.
pub(super) fn validate_file_tree(tree: &Value, name_shown: &str) -> Result<()> {
    let mut parts = Vec::new();
    let mut paths = Vec::new();
    walk_tree(tree, &mut parts, &mut paths, name_shown)?;
    if let Some(why) = listing_problems(paths.iter().map(String::as_str))
        .into_iter()
        .next()
    {
        return Err(Error::Unsafe(format!("{name_shown}: refusing {why}")));
    }
    Ok(())
}
