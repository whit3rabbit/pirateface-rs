//! Paths and OS errors spelled the way the Python client prints them, so `pf origin` and `pf dedupe`
//! lines match it.

use std::path::{Component, Path, PathBuf};

use crate::error::Error;

/// A path as Python's `Path(raw)` spells it: no "." parts, no doubled or trailing slashes.
pub(crate) fn python_path(p: &Path) -> PathBuf {
    let out: PathBuf = p
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect();
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Python's `repr(str)` for ordinary paths: single quotes unless the text holds one and no double quote.
fn repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(q);
    for c in s.chars() {
        if c == '\\' || c == q {
            out.push('\\');
        }
        out.push(c);
    }
    out.push(q);
    out
}

/// Python's `repr(bytes)`: b'..' with \\xNN for anything not printable ASCII.
pub(crate) fn bytes_repr(b: &[u8]) -> String {
    let q = if b.contains(&b'\'') && !b.contains(&b'"') {
        '"'
    } else {
        '\''
    };
    let mut out = format!("b{q}");
    for &c in b {
        match c {
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            _ if c as char == q => {
                out.push('\\');
                out.push(q);
            }
            0x20..=0x7e => out.push(c as char),
            _ => out.push_str(&format!("\\x{c:02x}")),
        }
    }
    out.push(q);
    out
}

/// `str(OSError)` as Python prints it: "[Errno 13] Permission denied: '/path'". Errors without an OS
/// code keep Rust's wording.
pub(crate) fn os_error(e: &std::io::Error, path: &Path) -> String {
    let Some(code) = e.raw_os_error() else {
        return e.to_string();
    };
    let text = e.to_string();
    let strerror = text
        .strip_suffix(&format!(" (os error {code})"))
        .unwrap_or(&text);
    format!(
        "[Errno {code}] {strerror}: {}",
        repr(&path.to_string_lossy())
    )
}

/// `str(OSError)` for a two-path call (link, rename): "[Errno 18] Cross-device link: 'a' -> 'b'".
#[cfg(unix)]
pub(crate) fn os_error2(e: &std::io::Error, from: &Path, to: &Path) -> String {
    let one = os_error(e, from);
    if e.raw_os_error().is_none() {
        return one;
    }
    format!("{one} -> {}", repr(&to.to_string_lossy()))
}

/// `os_error` for a crate error that wraps an I/O failure on a path.
pub(crate) fn error(e: &Error) -> String {
    match e {
        Error::Io { path, source } => os_error(source, path),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_path_normalizes() {
        assert_eq!(python_path(Path::new("./a//b/")), PathBuf::from("a/b"));
        assert_eq!(python_path(Path::new("./")), PathBuf::from("."));
        assert_eq!(python_path(Path::new("/x/./y")), PathBuf::from("/x/y"));
    }

    #[test]
    fn bytes_like_python() {
        assert_eq!(bytes_repr(b"no"), "b'no'");
        assert_eq!(bytes_repr(&[0x00, b'\'']), "b\"\\x00'\"");
        assert_eq!(bytes_repr(b"\n\\"), "b'\\n\\\\'");
    }

    #[test]
    fn errno_like_python() {
        let e = std::io::Error::from_raw_os_error(2);
        let got = os_error(&e, Path::new("/a/b'c"));
        assert!(got.starts_with("[Errno 2] "), "{got}");
        assert!(got.ends_with(": \"/a/b'c\""), "{got}");
        assert!(!got.contains("os error"), "{got}");
    }
}
