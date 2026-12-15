//! Internal FFI helpers for `ffi.rs`: panic guarding, TLS error storage, and pointer conversions.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::Arc;

use pirateface_bindings_shared::{BindError, BindResult, CancelHandle, EventData, Listener};
use serde::Serialize;

use crate::ffi::{PF_ERROR, PF_OK, pf_cancel, pf_client, pf_event_cb};

thread_local! {
    static LAST_ERROR: RefCell<Option<BindError>> = const { RefCell::new(None) };
}

pub(crate) fn set_error(e: BindError) {
    let _ = LAST_ERROR.try_with(|l| {
        if let Ok(mut slot) = l.try_borrow_mut() {
            *slot = Some(e);
        }
    });
}

pub(crate) fn last_error_ptr() -> *mut c_char {
    LAST_ERROR
        .try_with(|l| {
            l.try_borrow()
                .ok()
                .and_then(|b| b.as_ref().and_then(|e| serde_json::to_string(e).ok()))
                .and_then(|j| CString::new(j).ok())
                .map_or(ptr::null_mut(), CString::into_raw)
        })
        .unwrap_or(ptr::null_mut())
}

/// Run `f`, record its error for `pf_last_error`, and never let a panic unwind into C.
pub(crate) fn guard(f: impl FnOnce() -> BindResult<()>) -> i32 {
    let _ = LAST_ERROR.try_with(|l| {
        if let Ok(mut slot) = l.try_borrow_mut() {
            *slot = None;
        }
    });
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
pub(crate) unsafe fn text<'a>(p: *const c_char, what: &str) -> BindResult<Option<&'a str>> {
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
pub(crate) unsafe fn required<'a>(p: *const c_char, what: &str) -> BindResult<&'a str> {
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
pub(crate) unsafe fn put_json(out: *mut *mut c_char, value: &impl Serialize) -> BindResult<()> {
    let json = serde_json::to_string(value)
        .map_err(|e| BindError::new("other", format!("could not encode the result: {e}")))?;
    // SAFETY: forwarded from the caller.
    unsafe { put_string(out, json) }
}

/// # Safety
/// `out` is NULL or valid for one pointer write.
pub(crate) unsafe fn put_string(out: *mut *mut c_char, s: String) -> BindResult<()> {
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
pub(crate) unsafe fn client<'a>(client: *const pf_client) -> BindResult<&'a pf_client> {
    // SAFETY: the caller promises a live client or NULL.
    unsafe { client.as_ref() }.ok_or_else(|| BindError::invalid("client is NULL"))
}

/// # Safety
/// `cancel` is NULL or a live `pf_cancel`.
pub(crate) unsafe fn cancel<'a>(cancel: *const pf_cancel) -> Option<&'a CancelHandle> {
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

pub(crate) fn listener(cb: pf_event_cb, user: *mut c_void) -> Option<Listener> {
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
