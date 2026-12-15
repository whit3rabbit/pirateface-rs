//! Progress output drawn into memory instead of a terminal, so these run the same on Linux, macOS and
//! Windows: every template parses and names only real fields, plain output is ASCII with no escapes,
//! and a download draws the lines a user sees. Whether `console` then emits the color escapes depends on
//! the real terminal, so color is checked in the templates, not on screen.
#![allow(clippy::unwrap_used)]

use std::io;
use std::sync::{Arc, Mutex};

use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle, TermLike};

use pirateface::download::{Event, Source};

use super::Renderer;
use crate::cli::style::{self, BYTES, TOTAL, plain};

const SOURCES: [Source; 4] = [
    Source::Swarm,
    Source::WebSeed,
    Source::HuggingFace,
    Source::Cached,
];

/// A terminal that keeps everything written to it, one entry per write: indicatif writes each bar line
/// in one call, padded to the width, and leaves the wrapping to the terminal.
#[derive(Debug, Clone, Default)]
struct Screen(Arc<Mutex<Vec<String>>>);

impl Screen {
    fn text(&self) -> String {
        self.0.lock().unwrap().join("\n")
    }

    fn lines_starting(&self, prefix: &str) -> Vec<String> {
        let writes = self.0.lock().unwrap();
        writes
            .iter()
            .flat_map(|w| w.lines())
            .filter(|l| l.starts_with(prefix))
            .map(str::to_owned)
            .collect()
    }

    fn target(&self) -> ProgressDrawTarget {
        ProgressDrawTarget::term_like(Box::new(self.clone()))
    }
}

impl TermLike for Screen {
    fn width(&self) -> u16 {
        120
    }
    fn move_cursor_up(&self, _: usize) -> io::Result<()> {
        Ok(())
    }
    fn move_cursor_down(&self, _: usize) -> io::Result<()> {
        Ok(())
    }
    fn move_cursor_right(&self, _: usize) -> io::Result<()> {
        Ok(())
    }
    fn move_cursor_left(&self, _: usize) -> io::Result<()> {
        Ok(())
    }
    fn write_line(&self, s: &str) -> io::Result<()> {
        self.0.lock().unwrap().push(s.to_owned());
        Ok(())
    }
    fn write_str(&self, s: &str) -> io::Result<()> {
        self.0.lock().unwrap().push(s.to_owned());
        Ok(())
    }
    fn clear_line(&self) -> io::Result<()> {
        Ok(())
    }
    fn flush(&self) -> io::Result<()> {
        Ok(())
    }
}

/// Every template pf draws, as written (with colors).
fn templates() -> Vec<String> {
    let mut all = vec![TOTAL.to_owned(), BYTES.to_owned()];
    for s in SOURCES {
        all.push(style::file(s, true));
        all.push(style::file(s, false));
    }
    all
}

/// The field names inside `{...}`, without width or style.
fn keys(template: &str) -> Vec<String> {
    template
        .split('{')
        .skip(1)
        .map(|rest| {
            let inner = rest.split('}').next().unwrap_or("");
            inner.split(':').next().unwrap_or("").to_owned()
        })
        .collect()
}

#[test]
fn every_template_parses_with_and_without_color() {
    for t in templates() {
        for color in [true, false] {
            let used = if color { t.clone() } else { plain(&t) };
            assert!(
                ProgressStyle::with_template(&used).is_ok(),
                "color={color}: {used}"
            );
        }
    }
}

#[test]
fn every_field_is_one_indicatif_draws() {
    // An unknown field draws as nothing, with no error: `{wide_bar.cyan/blue}` (style without a colon)
    // is such a field.
    let known = [
        "prefix",
        "wide_msg",
        "bar",
        "wide_bar",
        "bytes",
        "total_bytes",
        "binary_bytes_per_sec",
        "eta",
    ];
    for t in templates() {
        for k in keys(&t) {
            assert!(known.contains(&k.as_str()), "{k:?} in {t}");
        }
    }
}

#[test]
fn plain_takes_out_styles_and_keeps_widths() {
    assert_eq!(
        plain("{prefix:.dim} {bar:20.cyan/blue} {bytes}/{total_bytes} {wide_bar:.cyan/blue} x.y"),
        "{prefix} {bar:20} {bytes}/{total_bytes} {wide_bar} x.y"
    );
    for t in templates() {
        let p = plain(&t);
        assert!(keys(&p).iter().all(|k| !k.contains('.')), "{p}");
        assert!(!p.contains(":."), "{p}");
        assert_eq!(keys(&p), keys(&t), "same fields, in order");
    }
}

#[test]
fn colored_templates_carry_their_colors() {
    assert!(TOTAL.contains("{bar:20.green/blue}"));
    assert!(BYTES.contains("{wide_bar:.cyan/blue}"));
    for s in SOURCES {
        let c = style::source_color(s);
        assert!(style::file(s, true).starts_with(&format!("{{prefix:.{c}}}")));
    }
    // Each source reads apart from the others.
    let colors: std::collections::HashSet<&str> =
        SOURCES.iter().map(|s| style::source_color(*s)).collect();
    assert_eq!(colors.len(), SOURCES.len());
}

fn draw_half(color: bool) -> String {
    let screen = Screen::default();
    let bar = ProgressBar::with_draw_target(Some(1000), screen.target())
        .with_style(style::style(BYTES, color));
    bar.set_position(500);
    bar.force_draw();
    screen.text()
}

#[test]
fn plain_bars_are_ascii_with_no_escapes() {
    let out = draw_half(false);
    assert!(out.contains("500 B/1000 B"), "{out}");
    assert!(
        out.contains('#') && out.contains('>') && out.contains('-'),
        "{out}"
    );
    assert!(out.is_ascii(), "{out}");
    assert!(!out.contains('\x1b'), "{out}");
}

#[test]
fn colored_bars_use_block_characters() {
    let out = draw_half(true);
    assert!(out.contains('█'), "{out}");
    assert!(!out.contains('#'), "{out}");
}

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn plan(files: usize, bytes: u64) -> Event {
    Event::Plan {
        repo: "org/model".into(),
        commit: COMMIT.into(),
        files,
        bytes,
        from: "Hugging Face".into(),
    }
}

#[test]
fn a_download_draws_notes_a_total_and_file_bars() {
    let screen = Screen::default();
    let r = Renderer::with_target(screen.target(), false, true, false, false);
    r.handle(plan(3, 1000));
    r.handle(Event::FileDone {
        path: "config.json".into(),
        source: Source::Cached,
        size: 100,
    });
    r.handle(Event::FileStart {
        path: "model.bin".into(),
        size: Some(800),
        source: Source::HuggingFace,
    });
    r.handle(Event::Progress {
        path: "model.bin".into(),
        done: 400,
        size: Some(800),
    });
    r.force_draw();

    let repo = screen.lines_starting("repo");
    assert!(
        repo.iter()
            .any(|l| l.contains("org/model @ 0123456789ab: 3 files")),
        "{repo:?}"
    );
    let total = screen.lines_starting("total");
    let last = total.last().unwrap();
    // The cached file is done but leaves the byte total: 1000 - 100 to fetch.
    assert!(
        last.contains("1/3 files") && last.contains("400 B/900 B"),
        "{last}"
    );
    let file = screen.lines_starting("Hugging Face");
    assert!(
        file.iter()
            .any(|l| l.contains("model.bin") && l.contains("400 B/800 B")),
        "{file:?}"
    );

    r.handle(Event::Fallback {
        path: "model.bin".into(),
        from: Source::HuggingFace,
        reason: "stalled".into(),
    });
    assert!(
        screen
            .text()
            .contains("model.bin: Hugging Face failed (stalled)")
    );
    r.handle(Event::FileDone {
        path: "model.bin".into(),
        source: Source::Swarm,
        size: 800,
    });
    r.finish();
    let done = screen.lines_starting("done");
    assert!(
        done.iter()
            .any(|l| l.contains("1 from swarm, 1 from cache")),
        "{done:?}"
    );
    assert!(r.total.lock().unwrap().is_none(), "the total bar is gone");
    assert!(r.bars.lock().unwrap().is_empty(), "every file bar is gone");
    assert!(
        !screen.text().contains('\x1b'),
        "no color asked, none drawn"
    );
}

#[test]
fn no_total_bar_unless_asked() {
    let screen = Screen::default();
    let r = Renderer::with_target(screen.target(), false, false, false, false);
    r.handle(plan(2, 10));
    r.handle(Event::FileStart {
        path: "a".into(),
        size: Some(10),
        source: Source::Swarm,
    });
    r.force_draw();
    assert!(
        screen.lines_starting("total").is_empty(),
        "{}",
        screen.text()
    );
    assert!(
        !screen.lines_starting("swarm").is_empty(),
        "{}",
        screen.text()
    );
}

#[test]
fn notes_dim_their_label_only_when_coloring() {
    for color in [true, false] {
        let screen = Screen::default();
        let r = Renderer::with_target(screen.target(), false, false, color, false);
        r.handle(Event::Note("hello".into()));
        let out = screen.text();
        assert!(out.contains("hello"), "{out}");
        assert_eq!(out.contains("\x1b[2m"), color, "{out:?}");
    }
}

#[test]
fn quiet_prints_no_notes() {
    let screen = Screen::default();
    let r = Renderer::with_target(screen.target(), true, true, false, false);
    r.handle(plan(1, 10));
    r.handle(Event::Note("hello".into()));
    r.finish();
    assert!(!screen.text().contains("hello"));
    assert!(screen.lines_starting("repo").is_empty());
}
