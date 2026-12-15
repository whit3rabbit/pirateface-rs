//! Resource limits on what a binding caller hands in. Checked here, once, so C, Node and UniFFI
//! callers hit the same bounds. A binding may be fed untrusted requests (a server relaying user
//! input), so nothing it accepts may scale sockets, memory or file handles without a cap.

use crate::error::{BindError, BindResult};

/// Files downloaded at once when the request leaves it at 0. Same as the library default.
pub const DEFAULT_CONCURRENCY: u32 = pirateface::download::DEFAULT_CONCURRENCY as u32;
/// Most files downloaded at once. Each one holds a socket, a file handle and a buffer.
pub const MAX_CONCURRENCY: u32 = 64;
/// Most explicitly selected files in one request.
pub const MAX_FILES: usize = 10_000;
/// Longest request JSON (C binding).
pub const MAX_REQUEST_JSON: usize = 1024 * 1024;
/// Longest options JSON (C binding).
pub const MAX_OPTIONS_JSON: usize = 64 * 1024;
/// Longest path or folder, in bytes. Above any real file system limit.
pub const MAX_PATH_BYTES: usize = 4096;
/// Longest short text field (repo, revision, quant, token), in bytes.
pub const MAX_FIELD_BYTES: usize = 1024;
/// Longest stall or metadata timeout: one day. Longer is a hung call, not a setting.
pub const MAX_TIMEOUT_SECS: f64 = 86_400.0;

/// Refuse `text` longer than `max` bytes. Names the field so the caller knows what to shorten.
pub fn check_len(what: &str, text: &str, max: usize) -> BindResult<()> {
    if text.len() > max {
        return Err(BindError::invalid(format!(
            "{what}: longer than {max} bytes"
        )));
    }
    Ok(())
}
