//! Bubble Tea owns the view. Indicatif draws it inline on stderr alongside retry notes.
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use bubbletea_rs::{Cmd, Model, Msg, Terminal, TerminalInterface, WindowSizeMsg};
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use pirateface::download::{Event, Source};
use pirateface::util::{size::human, text::printable};

const LOGO: &str = include_str!("../../assets/logo.ans");
const ASCII: &str = include_str!("../../assets/logo.txt");
const GOLD: &str = "\x1b[1;38;2;255;211;30m";
const MUTED: &str = "\x1b[38;2;158;166;184m";
const RESET: &str = "\x1b[0m";

#[derive(Default)]
struct Transfer {
    name: String,
    revision: String,
    magnet: bool,
    files: usize,
    completed: usize,
    bytes: u64,
    verified: u64,
    active: BTreeMap<String, (Source, u64)>,
    width: usize,
    height: usize,
    color: bool,
    unknown: bool,
}

fn clip(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in printable(text).chars() {
        used += if c.is_ascii() { 1 } else { 2 };
        if used > width.saturating_sub(1) {
            out.push('…');
            break;
        }
        out.push(if c.is_control() { ' ' } else { c });
    }
    out
}

impl Model for Transfer {
    fn init() -> (Self, Option<Cmd>) {
        (Self::default(), None)
    }

    fn update(&mut self, msg: Msg) -> Option<Cmd> {
        if let Some(size) = msg.downcast_ref::<WindowSizeMsg>() {
            self.width = usize::from(size.width);
            self.height = usize::from(size.height);
        } else if let Ok(event) = msg.downcast::<Event>() {
            match *event {
                Event::Plan {
                    repo,
                    files,
                    bytes,
                    commit,
                    ..
                } => {
                    self.name = repo;
                    self.files = files;
                    self.bytes = bytes;
                    self.revision = commit;
                }
                Event::FileStart { path, source, size } => {
                    self.unknown |= size.is_none();
                    self.active.insert(path, (source, 0));
                }
                Event::Progress { path, done, .. } => {
                    if let Some((_, count)) = self.active.get_mut(&path) {
                        *count = done;
                    }
                }
                Event::Fallback { path, .. } => {
                    self.active.remove(&path);
                }
                Event::FileDone { path, size, .. } => {
                    self.active.remove(&path);
                    self.verified = self.verified.saturating_add(size);
                    self.completed += 1;
                }
                Event::Note(_) => {}
            }
        }
        None
    }

    fn view(&self) -> String {
        let wide = self.width >= 68 && self.height >= 18;
        let width = self
            .width
            .saturating_sub(if wide { 35 } else { 2 })
            .clamp(1, 64);
        let (gold, dim, reset) = if self.color {
            (GOLD, MUTED, RESET)
        } else {
            ("", "", "")
        };
        let done = self
            .active
            .values()
            .fold(self.verified, |n, (_, v)| n.saturating_add(*v));
        let size = human(done);
        let name = clip(&self.name, width);
        let compact = format!("{size}  {name}");
        if width < 29 || self.height < 12 {
            return clip(&compact, width);
        }
        let (bar, volume) = if self.bytes == 0 || self.unknown || done > self.bytes {
            (
                format!("{gold}{}{reset}", clip(&size, width)),
                "Total size unknown".into(),
            )
        } else {
            let percent = u128::from(done) * 100 / u128::from(self.bytes);
            let cells = width - 6;
            let filled = (percent as usize * cells) / 100;
            let (on, off) = if self.color {
                ("━", "─")
            } else {
                ("#", "-")
            };
            (
                format!(
                    "{gold}{}{dim}{}{reset} {percent:>3}%",
                    on.repeat(filled),
                    off.repeat(cells - filled)
                ),
                format!("{size} / {}", human(self.bytes)),
            )
        };
        let files = if self.magnet {
            format!("{} files", self.files)
        } else {
            format!("{} / {} files", self.completed, self.files)
        };
        let id = if self.magnet { "Info hash" } else { "Revision" };
        let sources = [Source::Swarm, Source::WebSeed, Source::HuggingFace]
            .into_iter()
            .filter(|s| self.active.values().any(|(v, _)| v == s))
            .map(|s| {
                if s == Source::Swarm {
                    "BitTorrent"
                } else {
                    s.label()
                }
            })
            .collect::<Vec<_>>()
            .join(" + ");
        let source = if self.active.is_empty()
            && self.completed > 0
            && (self.magnet || self.completed == self.files)
        {
            "Complete"
        } else if sources.is_empty() {
            "Waiting"
        } else {
            &sources
        };
        let path = self.active.keys().next().map_or("", String::as_str);
        let mut rows = vec![
            format!("{gold}{name}{reset}"),
            format!("{dim}{id}   {}{reset}", clip(&self.revision, 13)),
            String::new(),
            bar,
            clip(&volume, width),
            String::new(),
            format!("{dim}Source     {reset}{}", clip(source, width - 11)),
            format!("{dim}Progress   {reset}{}", clip(&files, width - 11)),
            format!("{dim}Transfers  {reset}{}", self.active.len()),
            clip(path, width),
        ];
        if !wide {
            rows.insert(0, format!("{gold}PIRATE FACE{reset}  unofficial"));
            return rows.join("\n");
        }
        rows.insert(9, String::new());
        let logo = if self.color { LOGO } else { ASCII };
        let mut lines = Vec::new();
        for (i, (art, plain)) in logo.lines().zip(ASCII.lines()).enumerate() {
            let data = i
                .checked_sub(2)
                .and_then(|n| rows.get(n))
                .map_or("", String::as_str);
            let gap = " ".repeat(32usize.saturating_sub(plain.len()));
            lines.push(format!(" {art}{gap}{data}").trim_end().to_owned());
        }
        lines.push(format!("          {gold}unofficial{reset}"));
        lines.join("\n")
    }
}

pub struct Dashboard {
    model: Transfer,
    bar: ProgressBar,
    last: Option<Instant>,
}

impl Dashboard {
    pub fn new(multi: &MultiProgress, magnet: bool, color: bool) -> Option<Self> {
        let style = ProgressStyle::with_template("{msg}").ok()?;
        let (mut model, _) = Transfer::init();
        model.magnet = magnet;
        model.color = color;
        let bar = multi.add(ProgressBar::new_spinner().with_style(style));
        Some(Self {
            model,
            bar,
            last: None,
        })
    }

    pub fn handle(&mut self, event: Event) {
        let progress = matches!(event, Event::Progress { .. });
        let finished = self.model.magnet && matches!(event, Event::FileDone { .. });
        self.model.update(Box::new(event));
        if finished {
            self.clear();
            return;
        }
        if progress
            && self
                .last
                .is_some_and(|t| t.elapsed() < Duration::from_millis(80))
        {
            return;
        }
        self.draw();
    }

    fn draw(&mut self) {
        let (width, height) = Terminal::new(None)
            .and_then(|t| t.size())
            .unwrap_or((60, 16));
        self.model.update(Box::new(WindowSizeMsg { width, height }));
        self.bar.set_message(self.model.view());
        self.last = Some(Instant::now());
    }

    pub fn clear(&self) {
        self.bar.finish_and_clear();
    }
}

/// Synthetic events exercise the same rendering path without reading config or connecting.
pub async fn preview() {
    let multi = MultiProgress::new();
    let Some(mut ui) = Dashboard::new(&multi, false, super::render::ansi()) else {
        return;
    };
    let path = "model-00003-of-00004.safetensors".to_owned();
    ui.handle(Event::Plan {
        repo: "Qwen/Qwen3-8B".into(),
        commit: "8bd92a173ceb".into(),
        files: 8,
        bytes: 16_000_000_000,
        from: "demo".into(),
    });
    for i in 0..4 {
        ui.handle(Event::FileDone {
            path: format!("part-{i}"),
            source: Source::Swarm,
            size: 2_000_000_000,
        });
    }
    ui.handle(Event::FileStart {
        path: path.clone(),
        size: Some(4_000_000_000),
        source: Source::Swarm,
    });
    for i in 0..=14 {
        ui.handle(Event::Progress {
            path: path.clone(),
            done: i * 160_000_000,
            size: Some(4_000_000_000),
        });
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    ui.draw();
    if multi.is_hidden() {
        eprintln!("{}", ui.model.view());
    }
    ui.bar.finish();
}

#[cfg(test)]
#[path = "dashboard_tests.rs"]
mod tests;
