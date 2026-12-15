//! Turns download events into progress bars and one-line notes on stderr. Stdout is left for results
//! (paths), so `pf download` composes in scripts like `hf download`.

use std::collections::HashMap;
use std::io::IsTerminal;
use std::sync::{Arc, Mutex};

use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget};

use pirateface::download::{Event, EventSink, Source};
use pirateface::util::size::human;
use pirateface::util::text::printable;
use pirateface::work::WorkProgress;

use super::style;
use super::total::Total;
use crate::config::{Env, env_text, process_env};

#[derive(Default)]
pub struct Summary {
    pub by_source: HashMap<Source, usize>,
}

pub struct Renderer {
    dashboard: Option<Mutex<super::dashboard::Dashboard>>,
    multi: MultiProgress,
    bars: Mutex<HashMap<String, ProgressBar>>,
    /// The whole-repo bar, when `show_total` and a plan has arrived.
    total: Mutex<Option<Total>>,
    show_total: bool,
    quiet: bool,
    /// Color and block characters, or plain ASCII: decided once, for every bar and note.
    color: bool,
    pub summary: Mutex<Summary>,
}

/// ANSI styling only on a terminal that shows it.
pub fn ansi() -> bool {
    std::io::stderr().is_terminal() && ansi_env(&process_env, cfg!(windows))
}

/// The environment's part of the Python client's rule: no NO_COLOR, no TERM=dumb, and on Windows only
/// Windows Terminal (it sets WT_SESSION; the classic console prints escapes as text). pf adds
/// CLICOLOR=0, compared as the `console` crate behind indicatif compares it, so bars, labels and
/// colors all switch off together.
pub fn ansi_env(env: Env, windows: bool) -> bool {
    env("NO_COLOR").is_none()
        && env_text(env, "TERM").as_deref() != Some("dumb")
        && env_text(env, "CLICOLOR").as_deref() != Some("0")
        && (!windows || env("WT_SESSION").is_some())
}

impl Renderer {
    /// `show_total`: a whole-repo bar above the file bars. Off where one bar already covers the whole
    /// torrent (magnet downloads, Smart Seeding).
    #[cfg(feature = "torrent")]
    pub fn new(quiet: bool, show_total: bool) -> Arc<Self> {
        Self::build(quiet, show_total, false)
    }

    pub fn download(quiet: bool, tui: bool, magnet: bool) -> Arc<Self> {
        Self::build(quiet, !magnet, tui)
    }

    fn build(quiet: bool, show_total: bool, tui: bool) -> Arc<Self> {
        let target = if quiet || !std::io::stderr().is_terminal() {
            ProgressDrawTarget::hidden()
        } else {
            ProgressDrawTarget::stderr()
        };
        let tui = tui && env_text(&process_env, "TERM").as_deref() != Some("dumb");
        Self::with_target(target, quiet, show_total, ansi(), tui)
    }

    /// `new` with the draw target and the color decision given (tests draw into memory).
    pub(super) fn with_target(
        target: ProgressDrawTarget,
        quiet: bool,
        show_total: bool,
        color: bool,
        tui: bool,
    ) -> Arc<Self> {
        let multi = MultiProgress::with_draw_target(target);
        let dashboard = if tui && !multi.is_hidden() {
            super::dashboard::Dashboard::new(&multi, !show_total, color).map(Mutex::new)
        } else {
            None
        };
        Arc::new(Renderer {
            dashboard,
            multi,
            bars: Mutex::new(HashMap::new()),
            total: Mutex::new(None),
            show_total,
            quiet,
            color,
            summary: Mutex::default(),
        })
    }

    pub fn note(&self, label: &str, text: &str) {
        if self.quiet {
            return;
        }
        let label = style::dim(&format!("{label:<13}"), self.color);
        let line = format!("{label}{}", printable(text));
        // A hidden draw target (stderr piped) drops println, so write the line directly there.
        if self.multi.is_hidden() {
            eprintln!("{line}");
        } else {
            let _ = self.multi.println(line);
        }
    }

    fn bar(&self, path: &str, size: Option<u64>, source: Source) -> ProgressBar {
        let style = style::style(&style::file(source, size.is_some()), self.color);
        let bar = self
            .multi
            .add(ProgressBar::new(size.unwrap_or(0)).with_style(style));
        bar.set_prefix(format!("{:<12}", source.label()));
        bar.set_message(printable(path).into_owned());
        bar
    }

    fn with_total(&self, f: impl FnOnce(&mut Total)) {
        if let Some(t) = self.total.lock().ok().as_mut().and_then(|t| t.as_mut()) {
            f(t);
        }
    }

    pub fn handle(&self, event: Event) {
        if let Event::FileDone { source, .. } = &event
            && let Ok(mut summary) = self.summary.lock()
        {
            *summary.by_source.entry(*source).or_default() += 1;
        }
        if let Event::Note(text) = &event {
            return self.note("note", text);
        }
        if let Event::Fallback { path, from, reason } = &event {
            self.note(
                "retry",
                &format!(
                    "{path}: {} failed ({reason}); trying the next source",
                    from.label()
                ),
            );
        }
        if let Some(ui) = &self.dashboard
            && let Ok(mut ui) = ui.lock()
        {
            ui.handle(event);
            return;
        }
        match event {
            Event::Plan {
                repo,
                commit,
                files,
                bytes,
                from,
            } => {
                if self.show_total
                    && let Ok(mut t) = self.total.lock()
                    && let Some(old) = t.replace(Total::new(&self.multi, bytes, files, self.color))
                {
                    old.clear();
                }
                let short: String = commit.chars().take(12).collect();
                self.note(
                    "repo",
                    &format!(
                        "{repo} @ {short}: {files} files, {} (file list from {from})",
                        human(bytes)
                    ),
                );
            }
            Event::FileStart { path, size, source } => {
                let bar = self.bar(&path, size, source);
                if let Some(old) = self.bars.lock().ok().and_then(|mut b| b.insert(path, bar)) {
                    old.finish_and_clear();
                }
            }
            Event::Progress { path, done, .. } => {
                if let Some(bar) = self.bars.lock().ok().and_then(|b| b.get(&path).cloned()) {
                    bar.set_position(done);
                }
                self.with_total(|t| t.progress(&path, done));
            }
            Event::Fallback { path, .. } => {
                if let Some(bar) = self.bars.lock().ok().and_then(|mut b| b.remove(&path)) {
                    bar.finish_and_clear();
                }
                self.with_total(|t| t.fallback(&path));
            }
            Event::FileDone { path, source, size } => {
                if let Some(bar) = self.bars.lock().ok().and_then(|mut b| b.remove(&path)) {
                    bar.finish_and_clear();
                }
                self.with_total(|t| t.finish(&path, size, source == Source::Cached));
                if source != Source::Cached {
                    self.note(source.label(), &format!("{path} ({})", human(size)));
                }
            }
            Event::Note(_) => {}
        }
    }

    pub fn sink(self: &Arc<Self>) -> EventSink {
        let me = self.clone();
        Arc::new(move |e| me.handle(e))
    }

    pub fn finish(&self) {
        if let Some(t) = self.total.lock().ok().and_then(|mut t| t.take()) {
            t.clear();
        }
        if let Some(ui) = &self.dashboard
            && let Ok(ui) = ui.lock()
        {
            ui.clear();
        }
        let counts = self
            .summary
            .lock()
            .map(|s| s.by_source.clone())
            .unwrap_or_default();
        let order = [
            Source::Swarm,
            Source::WebSeed,
            Source::HuggingFace,
            Source::Cached,
        ];
        let parts: Vec<String> = order
            .iter()
            .filter_map(|s| counts.get(s).map(|n| format!("{n} from {}", s.label())))
            .collect();
        if !parts.is_empty() {
            self.note("done", &parts.join(", "));
        }
    }
}

#[cfg(test)]
impl Renderer {
    /// Draw every bar now, past indicatif's rate limit.
    fn force_draw(&self) {
        if let Ok(bars) = self.bars.lock() {
            bars.values().for_each(ProgressBar::force_draw);
        }
        self.with_total(|t| t.force_draw());
    }
}

/// Byte progress of one task (a `pf work` job, a torrent being hashed) on stderr, only on a terminal
/// and not under PF_QUIET (as tqdm is).
pub struct ByteBar {
    bar: Mutex<Option<ProgressBar>>,
    shown: bool,
    color: bool,
}

impl ByteBar {
    pub fn new(quiet: bool) -> Self {
        ByteBar {
            bar: Mutex::new(None),
            shown: !quiet && std::io::stderr().is_terminal(),
            color: ansi(),
        }
    }
}

impl WorkProgress for ByteBar {
    fn start(&self, total: u64) {
        if !self.shown {
            return;
        }
        let style = style::style(style::BYTES, self.color);
        let bar = ProgressBar::with_draw_target(Some(total), ProgressDrawTarget::stderr())
            .with_style(style);
        if let Ok(mut b) = self.bar.lock() {
            *b = Some(bar);
        }
    }

    fn advance(&self, bytes: u64) {
        if let Some(b) = self.bar.lock().ok().as_ref().and_then(|b| b.as_ref()) {
            b.inc(bytes);
        }
    }

    fn reuse(&self, bytes: u64) {
        // Counted as done, not as downloaded: the rate shows only what streams now.
        if let Some(b) = self.bar.lock().ok().as_ref().and_then(|b| b.as_ref()) {
            b.inc(bytes);
            b.reset_eta();
        }
    }

    fn finish(&self) {
        if let Some(b) = self.bar.lock().ok().and_then(|mut b| b.take()) {
            b.finish_and_clear();
        }
    }
}

#[cfg(test)]
#[path = "render_tests.rs"]
mod screen;

#[cfg(test)]
mod tests {
    use super::ansi_env;
    use crate::config::test_env;

    #[test]
    fn ansi_follows_the_python_rules() {
        let on = |env: &[(&str, &str)], windows| ansi_env(&test_env(env), windows);
        assert!(on(&[("TERM", "xterm")], false));
        assert!(
            !on(&[("NO_COLOR", "")], false),
            "NO_COLOR counts when set at all"
        );
        assert!(!on(&[("TERM", "dumb")], false));
        assert!(!on(&[], true), "classic Windows console");
        assert!(on(&[("WT_SESSION", "x")], true));
        assert!(!on(&[("WT_SESSION", "x"), ("NO_COLOR", "1")], true));
        assert!(!on(&[("CLICOLOR", "0")], false), "pf only");
        assert!(!on(&[("WT_SESSION", "x"), ("CLICOLOR", "0")], true));
        for other in ["1", "", " 0"] {
            assert!(
                on(&[("CLICOLOR", other)], false),
                "{other:?}: as console reads it"
            );
        }
    }
}
