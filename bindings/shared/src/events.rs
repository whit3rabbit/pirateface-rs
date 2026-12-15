//! Rate limiting for download events. The library reports progress for every received chunk; a
//! foreign listener (a JS callback, a C function, a Swift closure) pays a thread hop or a queue slot
//! for each, so progress is cut to a few updates a second per file before it crosses the boundary.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::{EventData, Listener};

/// Least time between two `progress` events for one file (about 10 a second).
pub const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// Wrap `inner` so `progress` events for a file arrive at most every `every`. Progress carries the
/// running total, so a dropped event loses nothing: the next one (or `file_done`) has the newer count.
/// Every other kind, and a file's final progress (`done == size`), always passes.
pub fn throttle(inner: Listener, every: Duration) -> Listener {
    // One entry per file in flight; `file_done` and `fallback` remove it, so it stays bounded by
    // the request's concurrency, not its file count.
    let last: Mutex<HashMap<String, Instant>> = Mutex::new(HashMap::new());
    Arc::new(move |e: EventData| {
        if let Some(path) = e.path.as_deref() {
            let mut last = last.lock().unwrap_or_else(PoisonError::into_inner);
            match e.kind.as_str() {
                "progress" => {
                    let now = Instant::now();
                    let finished = e.size.is_some_and(|s| e.done == Some(s));
                    let recent = last
                        .get(path)
                        .is_some_and(|t| now.duration_since(*t) < every);
                    if recent && !finished {
                        return;
                    }
                    last.insert(path.to_owned(), now);
                }
                "file_done" | "fallback" => {
                    last.remove(path);
                }
                _ => {}
            }
        }
        // The lock is released before calling out: a listener may be slow or re-entrant.
        inner(e)
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn ev(kind: &str, path: &str, done: u64, size: u64) -> EventData {
        EventData {
            kind: kind.into(),
            path: Some(path.into()),
            done: Some(done),
            size: Some(size),
            ..Default::default()
        }
    }

    fn collect(every: Duration) -> (Listener, Arc<Mutex<Vec<EventData>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let inner: Listener = Arc::new(move |e| s.lock().unwrap().push(e));
        (throttle(inner, every), seen)
    }

    #[test]
    fn progress_is_thinned_per_file_and_final_events_always_pass() {
        let (l, seen) = collect(Duration::from_secs(3600));
        l(ev("file_start", "a", 0, 100));
        for done in 1..=50 {
            l(ev("progress", "a", done, 100));
            l(ev("progress", "b", done, 100));
        }
        l(ev("progress", "a", 100, 100));
        l(ev("fallback", "b", 50, 100));
        l(ev("progress", "b", 51, 100));
        l(ev("file_done", "a", 100, 100));
        let kinds: Vec<_> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|e| (e.kind.clone(), e.path.clone().unwrap(), e.done.unwrap()))
            .collect();
        let want = [
            ("file_start", "a", 0),
            ("progress", "a", 1),
            ("progress", "b", 1),
            ("progress", "a", 100),
            ("fallback", "b", 50),
            // A fallback restarts the file: its first progress shows at once.
            ("progress", "b", 51),
            ("file_done", "a", 100),
        ];
        let want: Vec<_> = want
            .iter()
            .map(|(k, p, d)| (k.to_string(), p.to_string(), *d))
            .collect();
        assert_eq!(kinds, want);
    }

    #[test]
    fn no_interval_passes_everything() {
        let (l, seen) = collect(Duration::ZERO);
        for done in 1..=5 {
            l(ev("progress", "a", done, 100));
        }
        assert_eq!(seen.lock().unwrap().len(), 5);
    }
}
