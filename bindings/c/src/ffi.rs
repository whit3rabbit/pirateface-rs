//! The exported functions. See `include/pirateface.h` for the C view.
//!
//! Strings returned through an `out` pointer (`*out_json`, `*out_path`) and by `pf_last_error` are
//! owned by the caller and freed with `pf_string_free`. On failure every `out` pointer is set to
//! NULL, so a caller can always free it unconditionally (`pf_string_free(NULL)` is a no-op).

// C spellings (`pf_client`, `pf_event_cb`): these names are what the header shows.
#![allow(non_camel_case_types)]

use std::ffi::{CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

use pirateface_bindings_shared::{BindError, CancelHandle, ClientOptions, Core, RequestData};

use crate::helpers::{
    cancel, client, guard, last_error_ptr, listener, put_json, put_string, required, text,
};

/// Success.
pub const PF_OK: i32 = 0;
/// Failure: details in `pf_last_error()`.
pub const PF_ERROR: i32 = 1;

/// A client. Create with `pf_client_new`, free with `pf_client_free`. Safe to share across threads.
pub struct pf_client {
    pub(crate) core: Core,
}

/// A cancel token. Create with `pf_cancel_new`, free with `pf_cancel_free` once no call uses it.
pub struct pf_cancel {
    pub(crate) handle: CancelHandle,
}

/// Receives one event as JSON (`kind`: plan, file_start, progress, fallback, file_done, note).
/// Called on one background thread per download, one event at a time and in order, never after
/// `pf_download`/`pf_get` returns (so `user` may be freed then). A slow callback delays later
/// events, not the download. `event_json` is valid only during the call. `user` is the pointer
/// given with the callback.
pub type pf_event_cb = Option<unsafe extern "C" fn(event_json: *const c_char, user: *mut c_void)>;

/// The library version, e.g. "0.2.0". Static: do not free.
#[unsafe(no_mangle)]
pub extern "C" fn pf_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast()
}

/// The calling thread's last error as JSON `{"code": ..., "message": ...}`, or NULL if the last
/// call succeeded. A new string each call: free each one with `pf_string_free`.
#[unsafe(no_mangle)]
pub extern "C" fn pf_last_error() -> *mut c_char {
    catch_unwind(last_error_ptr).unwrap_or(ptr::null_mut())
}

/// Free a string this library returned through an `out` pointer or from `pf_last_error`. NULL is
/// ignored. Do not use it on `pf_version()` (static) or on an event's `event_json` (borrowed).
///
/// Returned strings are read-only: the caller must pass back the exact pointer it got, with the
/// bytes and the terminating NUL unchanged. Writing into the string (even shortening it with an
/// early NUL) or freeing it with `free()` is undefined behavior, because the allocation is
/// rebuilt from its length.
///
/// # Safety
/// `s` is NULL or a string from this library, unmodified and freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pf_string_free(s: *mut c_char) {
    if !s.is_null() {
        // SAFETY: made by `CString::into_raw` here, and the caller frees it once.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { CString::from_raw(s) })));
    }
}

/// Create a client. Settings come from the environment (like the `pf` CLI), then `options_json`
/// on top (NULL or "" for none; unknown keys are refused). Keys: hfToken, hfCache, cacheDir,
/// hfFirst, useSwarm, disabled, noUpload, uploadRate, downloadRate, stallTimeoutSecs,
/// metadataTimeoutSecs. At most 64 KiB; timeouts at most 86400 seconds. `*out` is NULL on failure.
///
/// # Safety
/// `options_json` is NULL or a NUL-terminated string; `out` is valid for one pointer write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pf_client_new(
    options_json: *const c_char,
    out: *mut *mut pf_client,
) -> i32 {
    guard(|| {
        if out.is_null() {
            return Err(BindError::invalid("out is NULL"));
        }
        // SAFETY: checked non-NULL; the caller promises it is writable. Cleared first so a
        // failure leaves NULL, never the caller's stale value.
        unsafe { *out = ptr::null_mut() };
        // SAFETY: forwarded from the caller.
        let opts =
            ClientOptions::from_json(unsafe { text(options_json, "options") }?.unwrap_or(""))?;
        let c = Box::new(pf_client {
            core: Core::new(&opts)?,
        });
        // SAFETY: checked non-NULL above.
        unsafe { *out = Box::into_raw(c) };
        Ok(())
    })
}

/// Free a client. Calls still running on other threads must have returned first. NULL is ignored.
///
/// # Safety
/// `client` is NULL or a client from `pf_client_new`, freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pf_client_free(client: *mut pf_client) {
    if !client.is_null() {
        // SAFETY: made by `Box::into_raw` in `pf_client_new`, freed once.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(client) })));
    }
}

/// Stop every call in progress on this client (they fail with code `cancelled`).
///
/// # Safety
/// `client` is NULL or a live client.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pf_client_cancel_all(client: *const pf_client) {
    // SAFETY: forwarded from the caller.
    if let Some(c) = unsafe { client.as_ref() } {
        let _ = catch_unwind(AssertUnwindSafe(|| c.core.cancel_all()));
    }
}

/// A new cancel token. Free with `pf_cancel_free`.
#[unsafe(no_mangle)]
pub extern "C" fn pf_cancel_new() -> *mut pf_cancel {
    catch_unwind(|| {
        Box::into_raw(Box::new(pf_cancel {
            handle: CancelHandle::new(),
        }))
    })
    .unwrap_or(ptr::null_mut())
}

/// Cancel every call this token was passed to. Safe from any thread, including a callback.
///
/// # Safety
/// `cancel` is NULL or a live token.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pf_cancel_cancel(cancel: *const pf_cancel) {
    // SAFETY: forwarded from the caller.
    if let Some(c) = unsafe { cancel.as_ref() } {
        let _ = catch_unwind(AssertUnwindSafe(|| c.handle.cancel()));
    }
}

/// Free a cancel token once no call is using it. NULL is ignored.
///
/// # Safety
/// `cancel` is NULL or a token from `pf_cancel_new`, freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pf_cancel_free(cancel: *mut pf_cancel) {
    if !cancel.is_null() {
        // SAFETY: made by `Box::into_raw` in `pf_cancel_new`, freed once.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(cancel) })));
    }
}

/// What a request covers, as JSON in `*out_json` (free with `pf_string_free`; NULL on failure).
/// `request_json`: {"repo": "owner/name", "revision"?, "files"?: [...], "localDir"?,
/// "concurrency"?}, at most 1 MiB, 10000 files and a concurrency of 64. `cancel` may be NULL.
///
/// # Safety
/// Pointers are NULL or valid as documented for each parameter.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pf_plan(
    client: *const pf_client,
    request_json: *const c_char,
    cancel: *const pf_cancel,
    out_json: *mut *mut c_char,
) -> i32 {
    guard(|| {
        if out_json.is_null() {
            return Err(BindError::invalid("out is NULL"));
        }
        // SAFETY: checked non-NULL; the caller promises it is writable. Cleared first so a
        // failure leaves NULL, never the caller's stale value.
        unsafe { *out_json = ptr::null_mut() };
        // SAFETY: forwarded from the caller (all four).
        let (c, req, h) = unsafe {
            (
                self::client(client)?,
                RequestData::from_json(required(request_json, "request")?)?,
                self::cancel(cancel),
            )
        };
        let plan = c.core.block_on(c.core.plan(req, h))?;
        // SAFETY: checked non-NULL above; forwarded from the caller.
        unsafe { put_json(out_json, &plan) }
    })
}

/// Download a repo (or some files). The result JSON (`repo`, `commit`, `root`, `files`) goes to
/// `*out_json` (free with `pf_string_free`; NULL on failure). `request_json` as for `pf_plan`.
/// `on_event` and `cancel` may be NULL. Progress events come at most about 10 a second per file.
///
/// # Safety
/// Pointers are NULL or valid as documented; `on_event` must be callable from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pf_download(
    client: *const pf_client,
    request_json: *const c_char,
    on_event: pf_event_cb,
    user: *mut c_void,
    cancel: *const pf_cancel,
    out_json: *mut *mut c_char,
) -> i32 {
    guard(|| {
        if out_json.is_null() {
            return Err(BindError::invalid("out is NULL"));
        }
        // SAFETY: checked non-NULL; the caller promises it is writable. Cleared first so a
        // failure leaves NULL, never the caller's stale value.
        unsafe { *out_json = ptr::null_mut() };
        // SAFETY: forwarded from the caller.
        let (c, req, h) = unsafe {
            (
                self::client(client)?,
                RequestData::from_json(required(request_json, "request")?)?,
                self::cancel(cancel),
            )
        };
        let out = c
            .core
            .block_on(c.core.download(req, listener(on_event, user), h))?;
        // SAFETY: checked non-NULL above; forwarded from the caller.
        unsafe { put_json(out_json, &out) }
    })
}

/// One file, like `hf_hub_download`: its local path in `*out_path` (free with `pf_string_free`;
/// NULL on failure). `revision`, `on_event` and `cancel` may be NULL.
///
/// # Safety
/// Pointers are NULL or valid as documented; `on_event` must be callable from any thread.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)] // flat C signature, mirrors pf_download plus repo/path
pub unsafe extern "C" fn pf_get(
    client: *const pf_client,
    repo: *const c_char,
    revision: *const c_char,
    path: *const c_char,
    on_event: pf_event_cb,
    user: *mut c_void,
    cancel: *const pf_cancel,
    out_path: *mut *mut c_char,
) -> i32 {
    guard(|| {
        if out_path.is_null() {
            return Err(BindError::invalid("out is NULL"));
        }
        // SAFETY: checked non-NULL; the caller promises it is writable. Cleared first so a
        // failure leaves NULL, never the caller's stale value.
        unsafe { *out_path = ptr::null_mut() };
        // SAFETY: forwarded from the caller.
        let (c, repo, rev, path, h) = unsafe {
            (
                self::client(client)?,
                required(repo, "repo")?.to_owned(),
                text(revision, "revision")?.map(str::to_owned),
                required(path, "path")?.to_owned(),
                self::cancel(cancel),
            )
        };
        let local = c
            .core
            .block_on(c.core.get(repo, rev, path, listener(on_event, user), h))?;
        // SAFETY: checked non-NULL above; forwarded from the caller.
        unsafe { put_string(out_path, local) }
    })
}

/// The site's answer for a repo, as JSON in `*out_json` (free with `pf_string_free`; NULL on
/// failure). `status`: found, not_listed, license_required, unusable.
/// `quant` and `cancel` may be NULL.
///
/// # Safety
/// Pointers are NULL or valid as documented.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pf_lookup(
    client: *const pf_client,
    repo: *const c_char,
    quant: *const c_char,
    cancel: *const pf_cancel,
    out_json: *mut *mut c_char,
) -> i32 {
    guard(|| {
        if out_json.is_null() {
            return Err(BindError::invalid("out is NULL"));
        }
        // SAFETY: checked non-NULL; the caller promises it is writable. Cleared first so a
        // failure leaves NULL, never the caller's stale value.
        unsafe { *out_json = ptr::null_mut() };
        // SAFETY: forwarded from the caller.
        let (c, repo, quant, h) = unsafe {
            (
                self::client(client)?,
                required(repo, "repo")?.to_owned(),
                text(quant, "quant")?.map(str::to_owned),
                self::cancel(cancel),
            )
        };
        let found = c.core.block_on(c.core.lookup(repo, quant, h))?;
        // SAFETY: checked non-NULL above; forwarded from the caller.
        unsafe { put_json(out_json, &found) }
    })
}
