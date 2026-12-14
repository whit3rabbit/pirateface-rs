//! The exported functions. See `include/pirateface.h` for the C view.

// C spellings (`pf_client`, `pf_event_cb`): these names are what the header shows.
#![allow(non_camel_case_types)]

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::Arc;

use pirateface_bindings_shared::{
    BindError, BindResult, CancelHandle, ClientOptions, Core, EventData, Listener, RequestData,
};
use serde::Serialize;

/// Success.
pub const PF_OK: i32 = 0;
/// Failure: details in `pf_last_error()`.
pub const PF_ERROR: i32 = 1;

/// A client. Create with `pf_client_new`, free with `pf_client_free`. Safe to share across threads.
pub struct pf_client {
    core: Core,
}

/// A cancel token. Create with `pf_cancel_new`, free with `pf_cancel_free` once no call uses it.
pub struct pf_cancel {
    handle: CancelHandle,
}

/// Receives one event as JSON (`kind`: plan, file_start, progress, fallback, file_done, note).
/// Called from background threads, possibly several at once; `event_json` is valid only during the
/// call. `user` is the pointer given with the callback.
pub type pf_event_cb = Option<unsafe extern "C" fn(event_json: *const c_char, user: *mut c_void)>;

thread_local! {
    static LAST_ERROR: RefCell<Option<BindError>> = const { RefCell::new(None) };
}

fn set_error(e: BindError) {
    LAST_ERROR.with(|l| *l.borrow_mut() = Some(e));
}

/// Run `f`, record its error for `pf_last_error`, and never let a panic unwind into C.
fn guard(f: impl FnOnce() -> BindResult<()>) -> i32 {
    LAST_ERROR.with(|l| *l.borrow_mut() = None);
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => PF_OK,
        Ok(Err(e)) => {
            set_error(e);
            PF_ERROR
        }
        Err(_) => {
            set_error(BindError::new(
                "other",
                "internal error (panic) in pirateface",
            ));
            PF_ERROR
        }
    }
}

/// Text from C: NULL is `None`, anything else must be UTF-8.
///
/// # Safety
/// `p` is NULL or a NUL-terminated string valid for the call.
unsafe fn text<'a>(p: *const c_char, what: &str) -> BindResult<Option<&'a str>> {
    if p.is_null() {
        return Ok(None);
    }
    // SAFETY: the caller promises a NUL-terminated string that outlives the call.
    let s = unsafe { CStr::from_ptr(p) };
    s.to_str()
        .map(Some)
        .map_err(|_| BindError::invalid(format!("{what} is not UTF-8")))
}

/// # Safety
/// As `text`; NULL is refused.
unsafe fn required<'a>(p: *const c_char, what: &str) -> BindResult<&'a str> {
    // SAFETY: forwarded from the caller.
    unsafe { text(p, what) }?.ok_or_else(|| BindError::invalid(format!("{what} is NULL")))
}

fn c_string(s: String) -> BindResult<CString> {
    CString::new(s).map_err(|_| BindError::new("other", "result contains a NUL byte"))
}

/// Write `value` as JSON to `*out`.
///
/// # Safety
/// `out` is NULL or valid for one pointer write.
unsafe fn put_json(out: *mut *mut c_char, value: &impl Serialize) -> BindResult<()> {
    let json = serde_json::to_string(value)
        .map_err(|e| BindError::new("other", format!("could not encode the result: {e}")))?;
    // SAFETY: forwarded from the caller.
    unsafe { put_string(out, json) }
}

/// # Safety
/// `out` is NULL or valid for one pointer write.
unsafe fn put_string(out: *mut *mut c_char, s: String) -> BindResult<()> {
    if out.is_null() {
        return Err(BindError::invalid("out is NULL"));
    }
    let c = c_string(s)?;
    // SAFETY: checked non-NULL; the caller promises it is writable.
    unsafe { *out = c.into_raw() };
    Ok(())
}

/// # Safety
/// `client` is NULL or a live `pf_client`.
unsafe fn client<'a>(client: *const pf_client) -> BindResult<&'a pf_client> {
    // SAFETY: the caller promises a live client or NULL.
    unsafe { client.as_ref() }.ok_or_else(|| BindError::invalid("client is NULL"))
}

/// # Safety
/// `cancel` is NULL or a live `pf_cancel`.
unsafe fn cancel<'a>(cancel: *const pf_cancel) -> Option<&'a CancelHandle> {
    // SAFETY: the caller promises a live token or NULL.
    unsafe { cancel.as_ref() }.map(|c| &c.handle)
}

/// The C caller's `user` pointer, moved to runtime threads. The header documents that the callback
/// (and so `user`) must be safe to call from any thread.
#[derive(Clone, Copy)]
struct UserPtr(*mut c_void);
// SAFETY: see above; this crate never dereferences it, only hands it back to the C callback.
unsafe impl Send for UserPtr {}
// SAFETY: as for Send.
unsafe impl Sync for UserPtr {}

fn listener(cb: pf_event_cb, user: *mut c_void) -> Option<Listener> {
    let cb = cb?;
    let user = UserPtr(user);
    Some(Arc::new(move |e: EventData| {
        let Ok(json) = serde_json::to_string(&e) else {
            return;
        };
        let Ok(c) = CString::new(json) else { return };
        let u = user;
        // SAFETY: a C function pointer the caller supplied, given a valid string for the call.
        unsafe { cb(c.as_ptr(), u.0) };
    }))
}

/// The library version, e.g. "0.2.0". Static: do not free.
#[unsafe(no_mangle)]
pub extern "C" fn pf_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast()
}

/// The calling thread's last error as JSON `{"code": ..., "message": ...}`, or NULL if the last
/// call succeeded. Free with `pf_string_free`.
#[unsafe(no_mangle)]
pub extern "C" fn pf_last_error() -> *mut c_char {
    LAST_ERROR.with(|l| {
        l.borrow()
            .as_ref()
            .and_then(|e| serde_json::to_string(e).ok())
            .and_then(|j| CString::new(j).ok())
            .map_or(ptr::null_mut(), CString::into_raw)
    })
}

/// Free a string this library returned. NULL is ignored.
///
/// # Safety
/// `s` is NULL or a string from this library, freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pf_string_free(s: *mut c_char) {
    if !s.is_null() {
        // SAFETY: made by `CString::into_raw` here, and the caller frees it once.
        drop(unsafe { CString::from_raw(s) });
    }
}

/// Create a client. Settings come from the environment (like the `pf` CLI), then `options_json`
/// on top (NULL or "" for none; unknown keys are refused). Keys: hfToken, hfCache, cacheDir,
/// hfFirst, useSwarm, disabled, noUpload, uploadRate, downloadRate, stallTimeoutSecs,
/// metadataTimeoutSecs.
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
    Box::into_raw(Box::new(pf_cancel {
        handle: CancelHandle::new(),
    }))
}

/// Cancel every call this token was passed to. Safe from any thread, including a callback.
///
/// # Safety
/// `cancel` is NULL or a live token.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pf_cancel_cancel(cancel: *const pf_cancel) {
    // SAFETY: forwarded from the caller.
    if let Some(c) = unsafe { cancel.as_ref() } {
        c.handle.cancel();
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
        drop(unsafe { Box::from_raw(cancel) });
    }
}

/// What a request covers, as JSON in `*out_json`. `request_json`: {"repo": "owner/name",
/// "revision"?, "files"?: [...], "localDir"?, "concurrency"?}. `cancel` may be NULL.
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
        // SAFETY: forwarded from the caller (all four).
        let (c, req, h) = unsafe {
            (
                self::client(client)?,
                RequestData::from_json(required(request_json, "request")?)?,
                self::cancel(cancel),
            )
        };
        let plan = c.core.block_on(c.core.plan(req, h))?;
        // SAFETY: forwarded from the caller.
        unsafe { put_json(out_json, &plan) }
    })
}

/// Download a repo (or some files). The result JSON (`repo`, `commit`, `root`, `files`) goes to
/// `*out_json`. `on_event` and `cancel` may be NULL.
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
        // SAFETY: forwarded from the caller.
        unsafe { put_json(out_json, &out) }
    })
}

/// One file, like `hf_hub_download`: its local path in `*out_path`. `revision`, `on_event` and
/// `cancel` may be NULL.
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
        // SAFETY: forwarded from the caller.
        unsafe { put_string(out_path, local) }
    })
}

/// The site's answer for a repo, as JSON (`status`: found, not_listed, license_required, unusable).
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
        // SAFETY: forwarded from the caller.
        unsafe { put_json(out_json, &found) }
    })
}
