//! The `pf dedupe` report, line for line what the Python client prints (including its "…" and "—").

use super::{Applied, Scan};

/// Python's `f"{n:,}"`.
pub(crate) fn commas(n: u64) -> String {
    let digits = n.to_string();
    // Groups of three from the right; digits are ASCII, so every chunk is valid UTF-8.
    let mut groups: Vec<&str> = digits
        .as_bytes()
        .rchunks(3)
        .map(|g| std::str::from_utf8(g).unwrap_or_default())
        .collect();
    groups.reverse();
    groups.join(",")
}

fn short(digest: &str) -> &str {
    digest.get(..16).unwrap_or(digest)
}

fn name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The scan report, the `pf seed --from-cache` tip and, for a dry run with something to link, the
/// `--apply` hint (stdout lines).
pub fn report_lines(scan: &Scan, apply: bool) -> Vec<String> {
    let mut out = vec![format!("cache: {}", scan.root.display())];
    if scan.store_files > 0 {
        out.push(format!(
            "shared store: {} blob(s), {} bytes",
            scan.store_files,
            commas(scan.store_bytes)
        ));
    } else {
        out.push(
            "no shared blob store found (empty cache or a huggingface_hub older than v1.32)".into(),
        );
    }
    out.push(format!(
        "per-repo blobs (pre-v1.32 layout): {} files, {} bytes",
        scan.per_repo_files,
        commas(scan.per_repo_bytes)
    ));
    out.push(format!(
        "duplicates of shared blobs: {} file(s), {} bytes reclaimable",
        scan.dups.len(),
        commas(scan.reclaim())
    ));
    for d in scan.dups.iter().take(10) {
        let pin = if d.nlink > 1 { "  (pinned)" } else { "" };
        out.push(format!(
            "  {:>12} B  {}/{}  sha256={}…{pin}",
            commas(d.size),
            d.repo,
            name(&d.blob),
            short(&d.sha256)
        ));
    }
    if scan.dups.len() > 10 {
        out.push(format!("  … {} more", scan.dups.len() - 10));
    }
    let (pinned_files, pinned_bytes) = scan.pinned_dups();
    if pinned_files > 0 {
        out.push(pinned_line(pinned_files, pinned_bytes));
    }
    if !scan.groups.is_empty() {
        out.push(format!(
            "cross-repo / per-repo duplicates in {} group(s) (not shared-store overlap): ~{} bytes reclaimable",
            scan.groups.len(),
            commas(scan.group_reclaim())
        ));
        for g in scan.groups.iter().take(10) {
            out.push(format!(
                "  {:>12} B  sha256={}…  in {} per-repo blob(s)",
                commas(g.reclaimable()),
                short(&g.sha256),
                g.files.len()
            ));
        }
        let (files, bytes) = scan.pinned_group_files();
        if files > 0 {
            out.push(pinned_line(files, bytes));
        }
    }
    if !scan.errors.is_empty() {
        out.push(format!("unreadable: {}", scan.errors.len()));
        out.extend(scan.errors.iter().take(10).map(|e| format!("  {e}")));
    }
    out.push(
        "tip: pf seed --from-cache seeds cached models straight from the cache with 0 extra disk"
            .into(),
    );
    if !apply && !scan.is_clean() {
        out.push(
            "dry run: pass --apply to hardlink duplicates onto the shared store (and the first copy in each cross-repo / per-repo group)"
                .into(),
        );
    }
    out
}

fn pinned_line(files: usize, bytes: u64) -> String {
    format!(
        "  pinned by other hardlinks: {files} file(s), {} bytes — left as-is, 0 bytes reclaimable",
        commas(bytes)
    )
}

/// The summary after `--apply` (stdout lines).
pub fn applied_lines(scan: &Scan, applied: &Applied) -> Vec<String> {
    let mut out = vec![format!(
        "hardlinked {}/{} shared-store duplicate(s) and {}/{} cross-repo / per-repo duplicate(s); ~{} bytes reported reclaimable",
        applied.shared.0,
        applied.shared.1,
        applied.groups.0,
        applied.groups.1,
        commas(scan.reclaim() + scan.group_reclaim())
    )];
    let pinned = scan.pinned_dups().0 + scan.pinned_group_files().0;
    if pinned > 0 {
        out.push(format!(
            "left {pinned} pinned file(s) as-is (other hardlinks keep their inodes alive)"
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::commas;

    #[test]
    fn commas_like_python() {
        assert_eq!(commas(0), "0");
        assert_eq!(commas(999), "999");
        assert_eq!(commas(1000), "1,000");
        assert_eq!(commas(1234567), "1,234,567");
        assert_eq!(format!("{:>12}", commas(1234567)), "   1,234,567");
    }
}
