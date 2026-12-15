//! Turns download events into progress bars and one-line notes on stderr. Stdout is left for results
//! (paths), so `pf download` composes in scripts like `hf download`.

use std::collections::HashMap;
use std::io::IsTerminal;
use std::sync::{Arc, Mutex};

use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};

use pirateface::download::{Event, EventSink, Source};
use pirateface::util::size::human;
use pirateface::util::text::printable;

use crate::config::{Env, env_text, process_env};

#[derive(Default)]
pub struct Summary {
    pub by_source: HashMap<Source, usize>,
}

pub struct Renderer {
    multi: MultiProgress,
    bars: Mutex<HashMap<String, ProgressBar>>,
    quiet: bool,
    pub summary: Mutex<Summary>,
}

/// ANSI styling only on a terminal that shows it.
pub fn ansi() -> bool {
    std::io::stderr().is_terminal() && ansi_env(&process_env, cfg!(windows))
}

/// The environment's part of the Python client's rule: no NO_COLOR, no TERM=dumb, and on Windows only
/// Windows Terminal (it sets WT_SESSION; the classic console prints escapes as text).
pub fn ansi_env(env: Env, windows: bool) -> bool {
    env("NO_COLOR").is_none()
        && env_text(env, "TERM").as_deref() != Some("dumb")
        && (!windows || env("WT_SESSION").is_some())
}

pub fn dim(s: &str) -> String {
    if ansi() {
        format!("\x1b[2m{s}\x1b[0m")
    } else {
        s.to_owned()
    }
}

impl Renderer {
    pub fn new(quiet: bool) -> Arc<Self> {
        let target = if quiet || !std::io::stderr().is_terminal() {
            ProgressDrawTarget::hidden()
        } else {
            ProgressDrawTarget::stderr()
        };
        Arc::new(Renderer {
            multi: MultiProgress::with_draw_target(target),
            bars: Mutex::new(HashMap::new()),
            quiet,
            summary: Mutex::default(),
        })
    }

    pub fn note(&self, label: &str, text: &str) {
        if self.quiet {
            return;
        }
        let line = format!("{}{}", dim(&format!("{label:<13}")), printable(text));
        // A hidden draw target (stderr piped) drops println, so write the line directly there.
        if self.multi.is_hidden() {
            eprintln!("{line}");
        } else {
            let _ = self.multi.println(line);
        }
    }

    fn bar(&self, path: &str, size: Option<u64>, source: Source) -> ProgressBar {
        let style = ProgressStyle::with_template(
            "{prefix:.dim} {wide_msg} {bytes}/{total_bytes} {binary_bytes_per_sec} {eta}",
        )
        .unwrap_or_else(|_| ProgressStyle::default_bar());
        let bar = self
            .multi
            .add(ProgressBar::new(size.unwrap_or(0)).with_style(style));
        bar.set_prefix(format!("{:<12}", source.label()));
        bar.set_message(printable(path).into_owned());
        bar
    }

    pub fn handle(&self, event: Event) {
        match event {
            Event::Plan {
                repo,
                commit,
                files,
                bytes,
                from,
            } => {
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
            }
            Event::Fallback { path, from, reason } => {
                if let Some(bar) = self.bars.lock().ok().and_then(|mut b| b.remove(&path)) {
                    bar.finish_and_clear();
                }
                self.note(
                    "retry",
                    &format!(
                        "{path}: {} failed ({reason}); trying the next source",
                        from.label()
                    ),
                );
            }
            Event::FileDone { path, source, size } => {
                if let Some(bar) = self.bars.lock().ok().and_then(|mut b| b.remove(&path)) {
                    bar.finish_and_clear();
                }
                if let Ok(mut s) = self.summary.lock() {
                    *s.by_source.entry(source).or_default() += 1;
                }
                if source != Source::Cached {
                    self.note(source.label(), &format!("{path} ({})", human(size)));
                }
            }
            Event::Note(text) => self.note("note", &text),
        }
    }

    pub fn sink(self: &Arc<Self>) -> EventSink {
        let me = self.clone();
        Arc::new(move |e| me.handle(e))
    }

    pub fn finish(&self) {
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
    }
}
