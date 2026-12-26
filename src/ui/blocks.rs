//! Transcript blocks and how they render. Each block caches its lines per
//! width; live blocks (running tools, streaming thoughts) re-render.
use super::markdown;
use super::text::{hard_wrap, sanitize, truncate, width, wrap};
use super::theme::{self, bold, fg, italic};
use crate::diff::DiffLine;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use std::time::{Duration, Instant};

pub const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Running,
    Ok,
    Failed,
}

pub struct Welcome {
    pub version: String,
    pub rows: Vec<(String, String)>,
    pub tips: Vec<(String, String)>,
}

pub struct Tool {
    pub id: String,
    pub verb: String,
    pub detail: String,
    pub depth: u8,
    pub status: Status,
    pub summary: String,
    pub diff: Vec<DiffLine>,
    pub output: String,
    pub started: Instant,
    pub took: Option<Duration>,
}

pub enum Kind {
    Welcome(Welcome),
    User { text: String, queued: bool },
    Assistant { text: String, streaming: bool },
    Thinking { text: String, streaming: bool, started: Instant, took: Option<Duration> },
    Tool(Tool),
    Note { level: Level, text: String },
    Panel { title: String, body: String },
    TurnEnd { text: String, level: Option<Level> },
    Divider(String),
}

pub struct Entry {
    pub kind: Kind,
    cache: Option<(usize, bool, Vec<Line<'static>>)>,
}

impl Entry {
    pub fn new(kind: Kind) -> Self {
        Entry { kind, cache: None }
    }

    pub fn touch(&mut self) {
        self.cache = None;
    }

    fn live(&self) -> bool {
        matches!(&self.kind, Kind::Tool(t) if t.status == Status::Running) || matches!(&self.kind, Kind::Thinking { streaming: true, .. })
    }

    pub fn lines(&mut self, w: usize, verbose: bool, tick: usize) -> &[Line<'static>] {
        let fresh = matches!(&self.cache, Some((cw, cv, _)) if *cw == w && *cv == verbose) && !self.live();
        if !fresh {
            let lines = render(&self.kind, w, verbose, tick);
            self.cache = Some((w, verbose, lines));
        }
        &self.cache.as_ref().expect("cache").2
    }
}

fn blank() -> Line<'static> {
    Line::default()
}

/// Strip harness-injected `<system-reminder>` blocks from user text.
pub fn strip_reminders(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("<system-reminder>") {
        out.push_str(&rest[..i]);
        match rest[i..].find("</system-reminder>") {
            Some(j) => rest = &rest[i + j + "</system-reminder>".len()..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

pub fn fmt_dur(d: Duration) -> String {
    let s = d.as_secs_f64();
    if s < 10.0 {
        format!("{s:.1}s")
    } else if s < 60.0 {
        format!("{}s", s as u64)
    } else {
        format!("{}m {}s", s as u64 / 60, s as u64 % 60)
    }
}

fn render(kind: &Kind, w: usize, verbose: bool, tick: usize) -> Vec<Line<'static>> {
    let w = w.max(20);
    match kind {
        Kind::Welcome(wel) => welcome(wel, w),
        Kind::User { text, queued } => user(text, *queued, w),
        Kind::Assistant { text, .. } => assistant(text, w),
        Kind::Thinking { text, streaming, started, took } => thinking(text, *streaming, *started, *took, w, verbose, tick),
        Kind::Tool(t) => tool(t, w, verbose, tick),
        Kind::Note { level, text } => note(*level, text, w),
        Kind::Panel { title, body } => panel(title, body, w),
        Kind::TurnEnd { text, level } => turn_end(text, *level, w),
        Kind::Divider(label) => {
            let label = format!(" {label} ");
            let side = w.saturating_sub(width(&label)) / 2;
            vec![blank(), Line::from(vec![Span::styled("─".repeat(side.min(30)), fg(theme::faint())), Span::styled(label, italic(theme::dim())), Span::styled("─".repeat(side.min(30)), fg(theme::faint()))])]
        }
    }
}

// ───────────────────────────── welcome ─────────────────────────────

const LOGO: [&str; 6] = ["███████╗███████╗", "██╔════╝╚══███╔╝", "█████╗    ███╔╝ ", "██╔══╝   ███╔╝  ", "███████╗███████╗", "╚══════╝╚══════╝"];

fn gradient(t: f32) -> ratatui::style::Color {
    if t < 0.5 { theme::mix(theme::GOLD, theme::CORAL, t * 2.0) } else { theme::mix(theme::CORAL, theme::VIOLET, (t - 0.5) * 2.0) }
}

fn welcome(wel: &Welcome, w: usize) -> Vec<Line<'static>> {
    let mut out = vec![blank()];
    let logo_w = 16;
    let show_logo = w >= logo_w + 4 + 44;
    let label_w = wel.rows.iter().map(|(k, _)| width(k)).max().unwrap_or(0);
    let info_w = w.saturating_sub(if show_logo { logo_w + 5 } else { 2 });
    let mut info: Vec<Vec<Span<'static>>> = Vec::new();
    info.push(vec![Span::styled("ezharness", bold(theme::accent())), Span::styled(format!(" v{}", wel.version), fg(theme::dim()))]);
    for (k, v) in &wel.rows {
        let mut spans = vec![Span::styled(format!("{k:<label_w$}  "), fg(theme::dim()))];
        let room = info_w.saturating_sub(label_w + 2);
        let shown = if k == "workspace" || k == "soul" { super::text::truncate_left(v, room) } else { truncate(v, room) };
        spans.push(Span::styled(shown, fg(theme::text())));
        info.push(spans);
    }
    let n = if show_logo { LOGO.len().max(info.len()) } else { info.len() };
    for i in 0..n {
        let mut spans: Vec<Span<'static>> = vec![Span::raw("  ")];
        if show_logo {
            match LOGO.get(i) {
                Some(row) => {
                    for (k, c) in row.chars().enumerate() {
                        let shadow = c != '█' && c != ' ';
                        let color = if shadow { theme::mix(theme::VIOLET, (40, 40, 60), 0.55) } else { gradient(k as f32 / (logo_w - 1) as f32) };
                        spans.push(Span::styled(c.to_string(), Style::new().fg(color)));
                    }
                }
                None => spans.push(Span::raw(" ".repeat(logo_w))),
            }
            spans.push(Span::raw("   "));
        }
        if let Some(row) = info.get(i) {
            spans.extend(row.iter().cloned());
        }
        out.push(Line::from(spans));
    }
    if !wel.tips.is_empty() {
        out.push(blank());
        let mut spans = vec![Span::raw("  ")];
        for (i, (key, what)) in wel.tips.iter().enumerate() {
            if i > 0 {
                spans.push(Span::styled("  ·  ", fg(theme::faint())));
            }
            spans.push(Span::styled(key.clone(), fg(theme::text())));
            spans.push(Span::styled(format!(" {what}"), fg(theme::dim())));
        }
        out.extend(wrap(spans, w, vec![], vec![Span::raw("  ")]));
    }
    out
}

// ─────────────────────────── conversation ───────────────────────────

fn user(text: &str, queued: bool, w: usize) -> Vec<Line<'static>> {
    let bg = theme::sel_bg();
    let base = Style::new().fg(theme::text()).bg(bg);
    let mut out = vec![blank()];
    let text = sanitize(text);
    let mut first = true;
    for para in text.split('\n') {
        let mut spans = vec![Span::styled(para.to_string(), base)];
        if queued && first && !text.contains('\n') {
            spans.push(Span::styled("  queued", Style::new().fg(theme::faint()).bg(bg).add_modifier(Modifier::ITALIC)));
        }
        let lead = if first { Span::styled(" ❯ ", Style::new().fg(theme::user()).bg(bg).add_modifier(Modifier::BOLD)) } else { Span::styled("   ", base) };
        for row in wrap(spans, w.saturating_sub(1), vec![lead], vec![Span::styled("   ", base)]) {
            let mut spans = row.spans;
            let used: usize = spans.iter().map(|s| width(&s.content)).sum();
            spans.push(Span::styled(" ".repeat(w.saturating_sub(used)), base));
            out.push(Line::from(spans));
        }
        first = false;
    }
    if queued && text.contains('\n') {
        out.push(Line::from(Span::styled("   queued — will be sent to the agent at its next step", italic(theme::faint()))));
    }
    out
}

fn assistant(text: &str, w: usize) -> Vec<Line<'static>> {
    let body = markdown::render(text, w.saturating_sub(2));
    let mut out = vec![blank()];
    for (i, l) in body.into_iter().enumerate() {
        let lead = if i == 0 { Span::styled("● ", fg(theme::soul())) } else { Span::raw("  ") };
        let mut spans = vec![lead];
        spans.extend(l.spans);
        out.push(Line::from(spans));
    }
    if out.len() == 1 {
        out.push(Line::from(Span::styled("● ", fg(theme::soul()))));
    }
    out
}

fn thinking(text: &str, streaming: bool, started: Instant, took: Option<Duration>, w: usize, verbose: bool, tick: usize) -> Vec<Line<'static>> {
    let mut out = vec![blank()];
    let head = if streaming {
        vec![Span::styled(format!("{} ", SPINNER[tick % SPINNER.len()]), fg(theme::soul())), Span::styled(format!("Thinking… {}", fmt_dur(started.elapsed())), italic(theme::dim()))]
    } else {
        let t = took.map(fmt_dur).unwrap_or_default();
        let hint = if verbose { "" } else { "  ctrl+o to expand" };
        vec![Span::styled("✻ ", fg(theme::soul())), Span::styled(format!("Thought for {t}"), italic(theme::dim())), Span::styled(hint.to_string(), fg(theme::faint()))]
    };
    out.push(Line::from(head));
    if !verbose && !streaming {
        return out;
    }
    let style = italic(theme::faint());
    let mut rows = Vec::new();
    for para in sanitize(text.trim()).split('\n') {
        rows.extend(wrap(vec![Span::styled(para.to_string(), style)], w, vec![Span::styled("  ┆ ", fg(theme::border()))], vec![Span::styled("  ┆ ", fg(theme::border()))]));
    }
    if !verbose && rows.len() > 4 {
        rows.drain(..rows.len() - 4);
    }
    out.extend(rows);
    out
}

fn tool(t: &Tool, w: usize, verbose: bool, tick: usize) -> Vec<Line<'static>> {
    let nest: Vec<Span<'static>> = if t.depth > 0 { vec![Span::styled("  │ ", fg(theme::border()))] } else { vec![] };
    let nest_w: usize = nest.iter().map(|s| width(&s.content)).sum();
    let iw = w.saturating_sub(nest_w);
    let mut out = if t.depth > 0 { vec![] } else { vec![blank()] };
    let (icon, icon_style) = match t.status {
        Status::Running => (SPINNER[tick % SPINNER.len()].to_string(), fg(theme::accent())),
        Status::Ok => ("●".to_string(), fg(theme::ok())),
        Status::Failed => ("●".to_string(), fg(theme::err())),
    };
    let took = match (t.status, t.took) {
        (Status::Running, _) => format!("  {}", fmt_dur(t.started.elapsed())),
        (_, Some(d)) if d.as_millis() >= 1500 => format!("  {}", fmt_dur(d)),
        _ => String::new(),
    };
    let verb_w = width(&t.verb) + 3;
    let detail = truncate(&sanitize(&t.detail).replace('\n', " "), iw.saturating_sub(verb_w + width(&took) + 1));
    let mut head = nest.clone();
    head.extend([Span::styled(format!("{icon} "), icon_style), Span::styled(t.verb.clone(), bold(theme::text())), Span::styled(format!(" {detail}"), fg(theme::dim())), Span::styled(took, fg(theme::faint()))]);
    out.push(Line::from(head));
    let gutter = |first: bool| -> Vec<Span<'static>> {
        let mut g = nest.clone();
        g.push(Span::styled(if first { "  ⎿ " } else { "    " }, fg(theme::faint())));
        g
    };
    match t.status {
        Status::Running => {
            let tail: Vec<&str> = t.output.lines().filter(|l| !l.trim().is_empty()).collect();
            let keep = if verbose { 20 } else { 5 };
            let start = tail.len().saturating_sub(keep);
            if tail.is_empty() {
                let mut l = gutter(true);
                l.push(Span::styled("running…", italic(theme::faint())));
                out.push(Line::from(l));
            }
            for (k, l) in tail[start..].iter().enumerate() {
                let mut row = gutter(k == 0);
                row.push(Span::styled(truncate(&sanitize(l), iw.saturating_sub(4)), fg(theme::faint())));
                out.push(Line::from(row));
            }
        }
        _ => {
            let style = if t.status == Status::Failed { fg(theme::err()) } else { fg(theme::dim()) };
            let summary = if t.summary.is_empty() { "done".to_string() } else { sanitize(&t.summary) };
            let rows = wrap(vec![Span::styled(summary, style)], w, gutter(true), gutter(false));
            out.extend(rows.into_iter().take(if verbose { 40 } else { 3 }));
            let user_cmd = t.id.starts_with("bang-");
            if (verbose || user_cmd) && !t.output.trim().is_empty() && t.diff.is_empty() {
                let lines: Vec<&str> = t.output.lines().collect();
                let start = lines.len().saturating_sub(if verbose { 60 } else { 12 });
                if start > 0 && !verbose {
                    let mut row = gutter(false);
                    row.push(Span::styled(format!("… {start} earlier lines (ctrl+o)"), fg(theme::faint())));
                    out.push(Line::from(row));
                }
                for l in &lines[start..] {
                    let mut row = gutter(false);
                    row.push(Span::styled(truncate(&sanitize(l), iw.saturating_sub(4)), fg(theme::faint())));
                    out.push(Line::from(row));
                }
            }
        }
    }
    if !t.diff.is_empty() {
        out.extend(diff_lines(&t.diff, iw.saturating_sub(4), if verbose { 600 } else { 14 }).into_iter().map(|l| {
            let mut spans = gutter(false);
            spans.extend(l.spans);
            Line::from(spans)
        }));
    }
    out
}

/// Render a diff with line numbers and colored backgrounds.
pub fn diff_lines(diff: &[DiffLine], w: usize, max: usize) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let num_w = diff
        .iter()
        .map(|d| match d {
            DiffLine::Ctx { new, .. } | DiffLine::Add { new, .. } => *new,
            DiffLine::Del { old, .. } => *old,
            DiffLine::Gap(_) => 0,
        })
        .max()
        .unwrap_or(0)
        .to_string()
        .len()
        .max(3);
    for d in diff.iter().take(max) {
        let (num, sign, text, style, sign_style) = match d {
            DiffLine::Ctx { new, text, .. } => (new.to_string(), " ", text.as_str(), fg(theme::dim()), fg(theme::faint())),
            DiffLine::Add { new, text } => (new.to_string(), "+", text.as_str(), Style::new().fg(theme::add_fg()).bg(theme::add_bg()), Style::new().fg(theme::add_fg()).bg(theme::add_bg()).add_modifier(Modifier::BOLD)),
            DiffLine::Del { old, text } => (old.to_string(), "-", text.as_str(), Style::new().fg(theme::del_fg()).bg(theme::del_bg()), Style::new().fg(theme::del_fg()).bg(theme::del_bg()).add_modifier(Modifier::BOLD)),
            DiffLine::Gap(s) => {
                out.push(Line::from(Span::styled(format!("{:>num_w$} {s}", "⋮"), fg(theme::faint()))));
                continue;
            }
        };
        let bg = match d {
            DiffLine::Add { .. } => Some(Style::new().bg(theme::add_bg())),
            DiffLine::Del { .. } => Some(Style::new().bg(theme::del_bg())),
            _ => None,
        };
        let first = vec![Span::styled(format!("{num:>num_w$} "), fg(theme::faint())), Span::styled(sign.to_string(), sign_style), Span::styled(" ", style)];
        let rest = vec![Span::raw(" ".repeat(num_w + 1)), Span::styled("  ", style)];
        let rows = hard_wrap(vec![Span::styled(sanitize(text), style)], w, first, rest, bg);
        out.extend(rows.into_iter().take(4));
    }
    if diff.len() > max {
        out.push(Line::from(Span::styled(format!("{:>num_w$} … {} more lines (ctrl+o to expand)", "", diff.len() - max), fg(theme::faint()))));
    }
    out
}

fn note(level: Level, text: &str, w: usize) -> Vec<Line<'static>> {
    let (mark, color, tstyle) = match level {
        Level::Info => ("›", theme::info(), fg(theme::dim())),
        Level::Warn => ("▲", theme::warn(), fg(theme::warn())),
        Level::Error => ("✗", theme::err(), fg(theme::err())),
    };
    let mut out = vec![];
    for (i, para) in sanitize(text).split('\n').enumerate() {
        let first = if i == 0 { vec![Span::styled(format!("  {mark} "), fg(color))] } else { vec![Span::raw("    ")] };
        out.extend(wrap(markdown::inline(para, tstyle), w, first, vec![Span::raw("    ")]));
    }
    out
}

fn panel(title: &str, body: &str, w: usize) -> Vec<Line<'static>> {
    let mut out = vec![blank()];
    let t = format!(" {title} ");
    out.push(Line::from(vec![Span::styled("──", fg(theme::border())), Span::styled(t.clone(), bold(theme::accent())), Span::styled("─".repeat(w.saturating_sub(width(&t) + 2).min(60)), fg(theme::border()))]));
    for l in markdown::render(body, w.saturating_sub(2)) {
        let mut spans = vec![Span::raw("  ")];
        spans.extend(l.spans);
        out.push(Line::from(spans));
    }
    out
}

fn turn_end(text: &str, level: Option<Level>, w: usize) -> Vec<Line<'static>> {
    let (mark, style) = match level {
        None => ("✓", fg(theme::faint())),
        Some(Level::Info) => ("◼", fg(theme::dim())),
        Some(Level::Warn) => ("◼", fg(theme::warn())),
        Some(Level::Error) => ("✗", fg(theme::err())),
    };
    let mut out = vec![];
    for (i, para) in sanitize(text).split('\n').enumerate() {
        let first = if i == 0 { vec![Span::styled(format!("  {mark} "), style)] } else { vec![Span::raw("    ")] };
        out.extend(wrap(vec![Span::styled(para.to_string(), style)], w, first, vec![Span::raw("    ")]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect()
    }

    #[test]
    fn reminders_are_hidden() {
        assert_eq!(strip_reminders("fix it\n\n<system-reminder>mode changed</system-reminder>"), "fix it");
        assert_eq!(strip_reminders("<system-reminder>x</system-reminder>hi"), "hi");
    }

    fn edit_tool(depth: u8, status: Status) -> Tool {
        Tool {
            id: "1".into(),
            verb: "Edit".into(),
            detail: "src/a_really_long_file_name_that_goes_on.rs".into(),
            depth,
            status,
            summary: "+1 −1".into(),
            diff: crate::diff::diff("a\nb\n", "a\nc\n", 2, 100),
            output: "line one\nline two\n".into(),
            started: Instant::now(),
            took: Some(Duration::from_secs(2)),
        }
    }

    #[test]
    fn blocks_fit_the_width() {
        for w in [24usize, 60, 100] {
            let kinds = [
                Kind::Welcome(Welcome { version: "0.3.0".into(), rows: vec![("soul".into(), "Ez".into()), ("model".into(), "some-model-with-a-very-long-name-indeed".into())], tips: vec![("/help".into(), "commands".into())] }),
                Kind::User { text: "hello there, this is a long message that wraps".into(), queued: true },
                Kind::Assistant { text: "# Hi\nSome **bold** text and `code`.".into(), streaming: false },
                Kind::Note { level: Level::Warn, text: "careful now, this wraps around".into() },
                Kind::TurnEnd { text: "2 rounds · 3.1s".into(), level: None },
                Kind::Tool(edit_tool(0, Status::Ok)),
                Kind::Tool(edit_tool(1, Status::Running)),
                Kind::Tool(edit_tool(1, Status::Failed)),
            ];
            for kind in &kinds {
                for verbose in [false, true] {
                    for l in plain(&render(kind, w, verbose, 3)) {
                        assert!(width(&l) <= w.max(20), "w={w}: {l:?}");
                    }
                }
            }
            let text = plain(&render(&kinds[5], w, false, 0));
            assert!(text.iter().any(|l| l.contains("+ c")), "{text:#?}");
        }
    }
}
