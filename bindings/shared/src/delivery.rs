//! Hands download events to the foreign listener on a thread of their own.
//!
//! The library calls its event sink inline, from inside the download task. If that sink were the
//! foreign listener, a slow one (a busy JS event loop, a paused debugger, a slow C or Swift callback)
//! would freeze the whole download and, with two runtime threads, the client; stall timers would then
//! fire on resume as if the source had stalled. So the sink only drops the event in a mailbox and
//! returns, and one delivery thread per download calls the listener.
//!
//! The mailbox stays bounded without dropping anything that matters: a file has at most one pending
//! `progress` (a newer one replaces it in place, as progress carries the running total), and the other
//! kinds are a handful per file, with files per request capped (`limits::MAX_FILES`).

use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use crate::error::{BindError, BindResult};
use crate::{EventData, Listener};

#[derive(Default)]
struct State {
    queue: VecDeque<EventData>,
    /// Sequence number of `queue[0]`; `queue[i]` is number `head + i`.
    head: u64,
    /// For each file, the pending `progress` a newer one may replace. Removed when any other event
    /// for that file is queued after it, so progress never jumps ahead of a fallback or file_done.
    open: HashMap<String, u64>,
    /// No more events: the thread delivers what is queued (or nothing, if discarded) and exits.
    closed: bool,
}

struct Mailbox {
    state: Mutex<State>,
    ready: Condvar,
}

impl Mailbox {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, e: EventData) {
        let mut s = self.lock();
        if s.closed {
            // A late event after the call returned: the listener must not run any more.
            return;
        }
        if let Some(path) = e.path.clone() {
            if e.kind == "progress" {
                if let Some(&seq) = s.open.get(&path) {
                    let at = seq.wrapping_sub(s.head) as usize;
                    if let Some(slot) = s.queue.get_mut(at) {
                        *slot = e;
                        return;
                    }
                }
                let seq = s.head.wrapping_add(s.queue.len() as u64);
                s.open.insert(path, seq);
            } else {
                s.open.remove(&path);
            }
        }
        s.queue.push_back(e);
        drop(s);
        self.ready.notify_one();
    }

    /// The next event, waiting for one; None once closed and drained.
    fn pop(&self) -> Option<EventData> {
        let mut s = self.lock();
        loop {
            if let Some(e) = s.queue.pop_front() {
                let seq = s.head;
                s.head = s.head.wrapping_add(1);
                if let Some(path) = e.path.as_deref()
                    && s.open.get(path) == Some(&seq)
                {
                    s.open.remove(path);
                }
                return Some(e);
            }
            if s.closed {
                return None;
            }
            s = self.ready.wait(s).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn close(&self, discard: bool) {
        let mut s = self.lock();
        s.closed = true;
        if discard {
            s.queue.clear();
            s.open.clear();
        }
        drop(s);
        self.ready.notify_all();
    }

    #[cfg(test)]
    fn pending(&self) -> usize {
        self.lock().queue.len()
    }
}

/// One download's delivery thread. Call [`Delivery::finish`] when the download returns; dropping it
/// instead (the call's future was dropped) discards what is queued and lets the thread exit.
pub struct Delivery {
    mailbox: Arc<Mailbox>,
    thread: Option<JoinHandle<()>>,
}

impl Delivery {
    pub fn start(listener: Listener) -> BindResult<Self> {
        let mailbox = Arc::new(Mailbox {
            state: Mutex::new(State::default()),
            ready: Condvar::new(),
        });
        let mb = mailbox.clone();
        let thread = std::thread::Builder::new()
            .name("pirateface-events".into())
            .spawn(move || {
                while let Some(e) = mb.pop() {
                    // A listener that panics gets no more events; the download carries on.
                    if catch_unwind(AssertUnwindSafe(|| listener(e))).is_err() {
                        mb.close(true);
                    }
                }
            })
            .map_err(|e| BindError::new("io", format!("could not start the event thread: {e}")))?;
        Ok(Delivery {
            mailbox,
            thread: Some(thread),
        })
    }

    /// The sink for the library: queues and returns at once, never waits on the listener.
    pub fn sink(&self) -> Listener {
        let mb = self.mailbox.clone();
        Arc::new(move |e| mb.push(e))
    }

    /// Stop taking events and wait, without holding a runtime thread, until the listener has had
    /// every queued one (none, if `discard`). After this no listener call is running or will start,
    /// which the C binding relies on: its caller may free `user` once `pf_download` returns.
    pub async fn finish(mut self, rt: &tokio::runtime::Handle, discard: bool) {
        self.mailbox.close(discard);
        if let Some(t) = self.thread.take() {
            // join() only fails if the thread panicked, and listener panics are caught above.
            let _ = rt.spawn_blocking(move || t.join()).await;
        }
    }

    #[cfg(test)]
    fn pending(&self) -> usize {
        self.mailbox.pending()
    }
}

impl Drop for Delivery {
    fn drop(&mut self) {
        // Not finished: the call was abandoned. Nothing waits for the events, so drop them; the
        // thread finishes the listener call in progress, if any, and exits.
        if self.thread.is_some() {
            self.mailbox.close(true);
        }
    }
}

#[cfg(test)]
#[path = "delivery_tests.rs"]
mod tests;
