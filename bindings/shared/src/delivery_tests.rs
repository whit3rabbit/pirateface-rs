#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::*;

fn ev(kind: &str, path: &str, done: u64) -> EventData {
    EventData {
        kind: kind.into(),
        path: Some(path.into()),
        done: Some(done),
        size: Some(1000),
        ..Default::default()
    }
}

/// What a gated listener recorded: (kind, path, done).
type Seen = Arc<Mutex<Vec<(String, String, u64)>>>;

/// A listener that records events and holds each call until `gate` is free, so a test can keep
/// the delivery thread busy while it queues more.
fn gated(gate: &Arc<Mutex<()>>) -> (Listener, Seen) {
    let seen: Seen = Arc::default();
    let (g, s) = (gate.clone(), seen.clone());
    let l: Listener = Arc::new(move |e: EventData| {
        let _held = g.lock().unwrap();
        s.lock()
            .unwrap()
            .push((e.kind, e.path.unwrap_or_default(), e.done.unwrap_or(0)));
    });
    (l, seen)
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Runtime::new().unwrap()
}

#[test]
fn progress_coalesces_in_place_and_order_is_kept() {
    let rt = rt();
    let gate = Arc::new(Mutex::new(()));
    let (l, seen) = gated(&gate);
    let d = Delivery::start(l).unwrap();
    let sink = d.sink();
    let held = gate.lock().unwrap();
    for e in [
        ev("file_start", "a", 0),
        ev("progress", "a", 1),
        ev("progress", "a", 2),
        ev("fallback", "a", 2),
        ev("progress", "a", 3),
        ev("progress", "b", 1),
        ev("progress", "a", 4),
        ev("file_done", "a", 1000),
        ev("progress", "b", 2),
    ] {
        sink(e);
    }
    drop(held);
    rt.block_on(d.finish(rt.handle(), false));
    let want = [
        ("file_start", "a", 0),
        // Replaced in place by the newer total.
        ("progress", "a", 2),
        ("fallback", "a", 2),
        // Queued after the fallback, so not merged into the progress before it.
        ("progress", "a", 4),
        ("progress", "b", 2),
        ("file_done", "a", 1000),
    ];
    let want: Vec<_> = want
        .iter()
        .map(|(k, p, d)| (k.to_string(), p.to_string(), *d))
        .collect();
    assert_eq!(*seen.lock().unwrap(), want);
}

#[test]
fn a_stuck_listener_never_blocks_the_sink_and_the_queue_stays_small() {
    let rt = rt();
    let gate = Arc::new(Mutex::new(()));
    let (l, seen) = gated(&gate);
    let d = Delivery::start(l).unwrap();
    let sink = d.sink();
    let held = gate.lock().unwrap();
    let t0 = Instant::now();
    for done in 0..10_000 {
        for p in ["a", "b", "c"] {
            sink(ev("progress", p, done));
        }
    }
    // Inline, with the listener stuck: pushing only touches the mailbox.
    assert!(t0.elapsed() < Duration::from_secs(5));
    // One pending progress per file, plus the one the thread may have taken.
    assert!(d.pending() <= 3, "{} pending", d.pending());
    drop(held);
    rt.block_on(d.finish(rt.handle(), false));
    let seen = seen.lock().unwrap();
    for p in ["a", "b", "c"] {
        let last = seen.iter().rev().find(|e| e.1 == p).unwrap();
        assert_eq!(last.2, 9_999, "{p}: the newest total arrives");
    }
}

#[test]
fn nothing_reaches_the_listener_after_finish() {
    let rt = rt();
    let gate = Arc::new(Mutex::new(()));
    let (l, seen) = gated(&gate);
    let d = Delivery::start(l).unwrap();
    let sink = d.sink();
    sink(ev("file_start", "a", 0));
    sink(ev("file_done", "a", 1000));
    rt.block_on(d.finish(rt.handle(), false));
    assert_eq!(seen.lock().unwrap().len(), 2, "finish waits for delivery");
    // A clone the library kept fires late: ignored.
    sink(ev("note", "a", 0));
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn a_panicking_listener_is_cut_off_and_finish_still_returns() {
    let rt = rt();
    let calls = Arc::new(Mutex::new(0));
    let c = calls.clone();
    let l: Listener = Arc::new(move |_| {
        *c.lock().unwrap() += 1;
        panic!("listener bug");
    });
    let d = Delivery::start(l).unwrap();
    let sink = d.sink();
    sink(ev("file_start", "a", 0));
    std::thread::sleep(Duration::from_millis(20));
    sink(ev("file_done", "a", 1000));
    rt.block_on(d.finish(rt.handle(), false));
    assert_eq!(*calls.lock().unwrap(), 1);
}

#[test]
fn dropping_without_finish_discards_the_queue_and_ends_the_thread() {
    let gate = Arc::new(Mutex::new(()));
    let (l, seen) = gated(&gate);
    // The thread owns the only other reference; it is released when the thread exits.
    let alive = Arc::new(());
    let a = alive.clone();
    let l: Listener = Arc::new(move |e| {
        let _keep = &a;
        l(e)
    });
    let d = Delivery::start(l).unwrap();
    let sink = d.sink();
    let held = gate.lock().unwrap();
    for done in 0..10 {
        sink(ev("file_start", &format!("f{done}"), 0));
    }
    drop(d);
    drop(held);
    let t0 = Instant::now();
    while Arc::strong_count(&alive) > 1 {
        assert!(t0.elapsed() < Duration::from_secs(5), "thread did not exit");
        std::thread::sleep(Duration::from_millis(5));
    }
    // At most the event the thread had already taken.
    assert!(seen.lock().unwrap().len() <= 1);
}
