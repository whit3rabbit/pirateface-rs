//! What a torrent's file list may contain. Every listed path becomes a path on disk under some folder,
//! so the download side and the seeding side ask the same questions here (port of `listing.py`).

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use super::text::printable;

// Names Windows can't store: reserved device names (with any extension, and the superscript digits
// Win32 also reserves), <>:"\|?* and control characters, and a trailing dot or space.
static WINDOWS_RESERVED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|COM[0-9¹²³]|LPT[0-9¹²³])(\..*)?$")
        .expect("static regex")
});
static WINDOWS_INVALID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[<>:"\\|?*\x00-\x1f]|[. ]$"#).expect("static regex"));

/// Why `rel` ("/"-separated) can't be written under a folder as-is, or None. A part that is empty, "."
/// or ".." or holds a backslash would leave the folder. Control characters are refused everywhere
/// (stricter than the Python client): the path is printed, and an escape sequence in it would drive the
/// terminal. With `windows`, names Windows can't store are refused too: there a drive letter, a stream
/// or a device name is another way out.
pub fn unsafe_path(rel: &str, windows: bool) -> Option<String> {
    let shown = || printable(rel);
    for part in rel.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains('\\') {
            return Some(format!("{}: leaves its folder", shown()));
        }
        if part.chars().any(char::is_control) {
            return Some(format!("{}: holds a control character", shown()));
        }
        if windows && (WINDOWS_RESERVED.is_match(part) || WINDOWS_INVALID.is_match(part)) {
            return Some(format!("{}: not a valid file name on Windows", shown()));
        }
    }
    None
}

/// `unsafe_path` with the Windows rules applied only when running on Windows.
pub fn unsafe_here(rel: &str) -> Option<String> {
    unsafe_path(rel, cfg!(windows))
}

/// Case folding for collision checks (close to Python's str.casefold for the names models use).
pub fn casefold(s: &str) -> String {
    s.to_lowercase().replace('ß', "ss")
}

/// Paths that would land on one file: one name once case is folded, or a file that is also a folder.
pub fn collisions<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut found = Vec::new();
    let mut files: HashMap<String, &str> = HashMap::new();
    let mut order = Vec::new();
    for p in paths {
        let key = casefold(p);
        match files.get(&key) {
            Some(first) if *first != p => {
                found.push(format!("{first} and {p}: one name once case is folded"))
            }
            Some(_) => found.push(format!("{p}: listed more than once")),
            None => {
                files.insert(key, p);
                order.push(p);
            }
        }
    }
    for p in order {
        let mut folder = p;
        while let Some((parent, _)) = folder.rsplit_once('/') {
            if let Some(file) = files.get(&casefold(parent)) {
                found.push(format!(
                    "{file} and {p}: one is a file, the other is a folder"
                ));
                break;
            }
            folder = parent;
        }
    }
    found
}

/// Every reason these paths can't be written under one folder, Windows names judged for this OS.
pub fn listing_problems<'a>(paths: impl IntoIterator<Item = &'a str> + Clone) -> Vec<String> {
    let mut problems: Vec<String> = paths.clone().into_iter().filter_map(unsafe_here).collect();
    problems.extend(collisions(paths));
    problems
}

/// "author/model" -> "author--model": the HF cache and seed folder naming.
pub fn repo_folder(repo: &str) -> String {
    repo.replace('/', "--")
}

/// The torrent root name of a repo@revision pack (Canonical Packing Standard v1.1, upstream #417):
/// `<org>--<repo>@<commit_12>`, the commit's first 12 hex characters in lower case. Pinned commits and
/// same-named repos of different orgs then never share a folder. A repo with no namespace keeps its bare
/// name, still with the commit suffix. `revision` is a checked 40-hex commit id.
pub fn packing_name(repo: &str, revision: &str) -> String {
    let short: String = revision.to_ascii_lowercase().chars().take(12).collect();
    match repo.rsplit_once('/') {
        Some((org, name)) => format!("{org}--{name}@{short}"),
        None => format!("{repo}@{short}"),
    }
}

/// "models--author--model" -> "author/model": only the first `--` after the prefix is a separator.
pub fn folder_repo(folder: &str) -> String {
    folder
        .strip_prefix("models--")
        .unwrap_or(folder)
        .replacen("--", "/", 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaving_the_folder() {
        for bad in ["", "a//b", "../x", "a/./b", "a/..", "/abs", "a\\b", "C:\\x"] {
            assert!(unsafe_path(bad, false).is_some(), "{bad}");
        }
        assert!(unsafe_path("a/b/model.safetensors", false).is_none());
    }

    #[test]
    fn windows_names() {
        for bad in [
            "CON", "nul.txt", "COM1", "LPT¹.x", "a:b", "trail.", "trail ", "x?y",
        ] {
            assert!(unsafe_path(bad, true).is_some(), "{bad}");
            assert!(
                unsafe_path(bad, false).is_none() || bad.contains('\\'),
                "{bad}"
            );
        }
        assert!(unsafe_path("CONSOLE.txt", true).is_none());
    }

    #[test]
    fn control_characters_everywhere() {
        for bad in ["ctl\u{1}", "a\u{1b}[2J/b", "dir\r/x", "c1\u{9b}"] {
            for windows in [false, true] {
                let why = unsafe_path(bad, windows).unwrap();
                assert!(!why.chars().any(|c| c.is_control()), "{why:?}");
            }
        }
    }

    #[test]
    fn collisions_found() {
        assert_eq!(collisions(["A.bin", "a.bin"]).len(), 1);
        assert_eq!(collisions(["a.bin", "a.bin"]).len(), 1);
        assert_eq!(collisions(["a", "a/b"]).len(), 1);
        assert_eq!(collisions(["x/a", "X/A/b"]).len(), 1);
        assert!(collisions(["a/b", "a/c", "a"]).len() == 2);
        assert!(collisions(["a/b", "b/a"]).is_empty());
    }

    #[test]
    fn folders() {
        assert_eq!(repo_folder("org/model"), "org--model");
        assert_eq!(folder_repo("models--models--x--y"), "models/x--y");
    }

    #[test]
    fn packing_names() {
        let rev = "ABCdef0123456789abcdef0123456789abcdef01";
        assert_eq!(packing_name("org/model", rev), "org--model@abcdef012345");
        assert_eq!(packing_name("model", rev), "model@abcdef012345");
    }
}
