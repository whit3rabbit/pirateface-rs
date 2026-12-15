//! The whole-repo bar `pf download` shows above its per-file bars: bytes to fetch, and how many files
//! are done. Files already on disk count as done but leave the byte total, so the rate and ETA show
//! only what is downloaded now (a cache hit lands in microseconds and would read as GiB/s).

use std::collections::{HashMap, HashSet};

use indicatif::{MultiProgress, ProgressBar};

use super::style;

/// Bytes counted per file. Kept apart from the bar so the arithmetic is testable without a terminal.
#[derive(Default)]
pub(super) struct Tally {
    credited: HashMap<String, u64>,
    finished: HashSet<String>,
    pub pos: u64,
    /// Bytes to fetch: the plan's known sizes, less files found on disk.
    pub len: u64,
    pub files: usize,
    pub done: usize,
}

impl Tally {
    fn set(&mut self, path: &str, bytes: u64) {
        let old = self.credited.insert(path.to_owned(), bytes).unwrap_or(0);
        self.pos = self.pos.saturating_sub(old).saturating_add(bytes);
    }

    /// A file's bytes so far. Ignored once the file is done, so a late report cannot lower it.
    pub fn progress(&mut self, path: &str, done: u64) {
        if !self.finished.contains(path) {
            self.set(path, done);
        }
    }

    /// A source failed: its bytes no longer count. The next source reports its own.
    pub fn fallback(&mut self, path: &str) {
        if !self.finished.contains(path) {
            self.set(path, 0);
        }
    }

    pub fn finish(&mut self, path: &str, size: u64) {
        self.set(path, size);
        if self.finished.insert(path.to_owned()) {
            self.done += 1;
        }
    }

    /// Already on disk: done, and its bytes leave the total instead of counting as fetched.
    pub fn cached(&mut self, path: &str, size: u64) {
        if self.finished.insert(path.to_owned()) {
            self.done += 1;
            self.len = self.len.saturating_sub(size);
        }
    }
}

pub(super) struct Total {
    bar: ProgressBar,
    tally: Tally,
}

impl Total {
    pub fn new(multi: &MultiProgress, bytes: u64, files: usize, color: bool) -> Self {
        let style = style::style(style::TOTAL, color);
        let bar = multi.insert(0, ProgressBar::new(bytes).with_style(style));
        bar.set_prefix(format!("{:<12}", "total"));
        let t = Total {
            bar,
            tally: Tally {
                len: bytes,
                files,
                ..Tally::default()
            },
        };
        t.draw();
        t
    }

    fn draw(&self) {
        let t = &self.tally;
        // A file of unknown size is not in the plan's total: grow it rather than run past 100%.
        self.bar.set_length(t.len.max(t.pos));
        self.bar.set_position(t.pos);
        // Short: at 80 columns the message gets about 11 characters.
        self.bar
            .set_message(format!("{}/{} files", t.done, t.files));
    }

    pub fn progress(&mut self, path: &str, done: u64) {
        self.tally.progress(path, done);
        self.draw();
    }

    pub fn fallback(&mut self, path: &str) {
        self.tally.fallback(path);
        self.draw();
    }

    /// `cached`: the file was already on disk, not fetched.
    pub fn finish(&mut self, path: &str, size: u64, cached: bool) {
        if cached {
            self.tally.cached(path, size);
        } else {
            self.tally.finish(path, size);
        }
        self.draw();
    }

    pub fn clear(self) {
        self.bar.finish_and_clear();
    }

    #[cfg(test)]
    pub fn force_draw(&self) {
        self.bar.force_draw();
    }
}

#[cfg(test)]
mod tests {
    use super::Tally;

    #[test]
    fn bytes_follow_each_file_and_a_fallback_rewinds_only_its_file() {
        let mut t = Tally {
            files: 3,
            ..Tally::default()
        };
        t.finish("cached.json", 10);
        t.progress("a.bin", 100);
        t.progress("b.bin", 50);
        t.progress("a.bin", 300);
        assert_eq!((t.pos, t.done), (360, 1));
        t.fallback("b.bin");
        assert_eq!(t.pos, 310, "only b.bin's bytes are taken back");
        t.progress("b.bin", 20);
        t.finish("a.bin", 400);
        t.finish("b.bin", 80);
        assert_eq!((t.pos, t.done), (490, 3));
    }

    #[test]
    fn a_cached_file_leaves_the_total_instead_of_counting_as_fetched() {
        let mut t = Tally {
            len: 1000,
            files: 2,
            ..Tally::default()
        };
        t.cached("big.bin", 900);
        assert_eq!((t.pos, t.len, t.done), (0, 100, 1));
        t.cached("big.bin", 900); // reported twice: taken out once
        t.finish("small.json", 100);
        assert_eq!((t.pos, t.len, t.done), (100, 100, 2));
    }

    #[test]
    fn a_done_file_is_counted_once() {
        let mut t = Tally::default();
        t.finish("a", 100);
        t.progress("a", 40); // a report that arrives after the file was placed
        t.fallback("a");
        t.finish("a", 100);
        assert_eq!((t.pos, t.done), (100, 1));
    }
}
