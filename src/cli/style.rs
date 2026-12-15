//! Progress bar templates and their colors. Each renderer decides once whether to color (`color`,
//! from `render::ansi()`, the Python client's rule) and every bar it draws follows that one decision.
//!
//! Colors live in the templates as indicatif style specs (`{bar:20.cyan/blue}`). Without color the
//! specs are taken out and the bar is drawn in ASCII: indicatif's own check (the `console` crate) would
//! turn ANSI on in the classic Windows console, where pf, like Python, shows none. Both read
//! `CLICOLOR=0` the same way, so it turns off colors, block characters and dim labels together.

use indicatif::ProgressStyle;

use pirateface::download::Source;

/// The whole-repo bar of `pf download`.
pub const TOTAL: &str = "{prefix:.bold} {wide_msg} {bar:20.green/blue} {bytes}/{total_bytes} {binary_bytes_per_sec:.dim} {eta:.dim}";

/// One task's bytes: torrent hashing, a `pf work` job.
pub const BYTES: &str =
    "{bytes}/{total_bytes} {wide_bar:.cyan/blue} {binary_bytes_per_sec:.dim} {eta:.dim}";

/// The label color of each source: the swarm green, Pirate Face's web seed cyan, Hugging Face yellow.
pub fn source_color(source: Source) -> &'static str {
    match source {
        Source::Swarm => "green",
        Source::WebSeed => "cyan",
        Source::HuggingFace => "yellow",
        Source::Cached => "dim",
    }
}

/// One file's bar. `sized`: without a known size there is no fill bar (an empty length draws as full).
pub fn file(source: Source, sized: bool) -> String {
    let c = source_color(source);
    if sized {
        format!(
            "{{prefix:.{c}}} {{wide_msg}} {{bar:20.cyan/blue}} {{bytes}}/{{total_bytes}} {{binary_bytes_per_sec:.dim}} {{eta:.dim}}"
        )
    } else {
        format!("{{prefix:.{c}}} {{wide_msg}} {{bytes}} {{binary_bytes_per_sec:.dim}}")
    }
}

/// `spec` without its style specs: `{bar:20.cyan/blue}` -> `{bar:20}`, `{prefix:.dim}` -> `{prefix}`.
/// Width and alignment stay; nothing outside braces changes.
pub fn plain(spec: &str) -> String {
    let mut out = String::with_capacity(spec.len());
    let (mut key, mut opts, mut styled) = (false, false, false);
    for c in spec.chars() {
        match c {
            '{' => {
                (key, opts, styled) = (true, false, false);
                out.push(c);
            }
            '}' if key => {
                (key, styled) = (false, false);
                if out.ends_with(':') {
                    out.pop(); // `{prefix:.dim}` had only a style after its colon
                }
                out.push(c);
            }
            ':' if key && !opts => {
                opts = true;
                out.push(c);
            }
            // indicatif reads a style after the width as `.style`; a bare key has none.
            '.' if key => styled = true,
            _ if styled => {}
            _ => out.push(c),
        }
    }
    out
}

/// The style for `spec`: colored with block characters, or plain in ASCII (as tqdm's `ascii=`, since a
/// console that prints escapes as text may not show block characters either).
pub fn style(spec: &str, color: bool) -> ProgressStyle {
    let template = if color { spec.to_owned() } else { plain(spec) };
    let style =
        ProgressStyle::with_template(&template).unwrap_or_else(|_| ProgressStyle::default_bar());
    if color {
        style
    } else {
        style.progress_chars("#>-")
    }
}

/// `s` dimmed, when coloring.
pub fn dim(s: &str, color: bool) -> String {
    if color {
        format!("\x1b[2m{s}\x1b[0m")
    } else {
        s.to_owned()
    }
}
