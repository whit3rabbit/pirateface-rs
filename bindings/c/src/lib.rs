//! C ABI over `pirateface_bindings_shared::Core`. Requests, results and events are JSON (the same
//! field names as the Node binding); handles are opaque. Calls block the calling thread.
//!
//! No panic crosses `extern "C"`: every entry point runs inside `guard`, which turns a panic into
//! an `other` error.

mod ffi;
mod helpers;

pub use ffi::*;
