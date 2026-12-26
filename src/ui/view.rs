//! Drawing: header, transcript, todo panel, activity line, input or
//! overlay, slash palette, and the status bar.
use super::blocks::{self, SPINNER};
use super::text::{hard_wrap, truncate, width, wrap};
use super::theme::{self, bold, fg, italic};
use super::{filtered, App, Overlay, PluginAsk};
use crate::plugins::{plain, Status};
use crate::config::Mode;
use crate::session::TodoStatus;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use ratatui::Frame;

const MAX_INPUT_ROWS: usize = 10;

pub fn mode_color(m: Mode) -> Color {
    match m {
        Mode::Auto => theme::ok(),
        Mode::Ask => theme::warn(),
        Mode::Plan => theme::info(),
    }
}

fn dark() -> Color {
    theme::rgb(22, 22, 30)
}

struct OverlayView {
    title: String,
    color: Color,
    body: Vec<Line<'static>>,
    options: Vec<Line<'static>>,
    footer: String,
    /// (row within options, column) for the text cursor.
    cursor: Option<(usize, usize)>,
}

impl App {
    pub(super) fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        if area.width < 24 || area.height < 8 {
            f.render_widget(Paragraph::new("ezharness: window too small"), area);
            return;
        }
        let w = area.width as usize;
        let max_bottom = (area.height as usize).saturating_sub(7).max(4);
        let ov = self.overlay.front().map(|o| self.overlay_view(o, w.saturating_sub(4)));
        let bottom_h = match &ov {
            Some(v) => (v.body.len() + v.options.len() + 2 + usize::from(!v.body.is_empty())).min(max_bottom),
            None => self.input_height(w).min(max_bottom),
        } as u16;
        let todo_h = self.todo_height(area.height as usize);
        let [header, body, todos, activity, bottom, status] = Layout::vertical([Constraint::Length(1), Constraint::Min(1), Constraint::Length(todo_h as u16), Constraint::Length(1), Constraint::Length(bottom_h), Constraint::Length(1)]).areas(area);
        self.draw_header(f, header);
        self.draw_transcript(f, body);
        self.draw_todos(f, todos);
        self.draw_activity(f, activity);
        match ov {
            Some(v) => self.draw_overlay(f, bottom, v),
            None => self.draw_input(f, bottom),
        }
        self.draw_status(f, status);
        self.draw_palette(f, body);
    }

    // ─────────────────────────────── header ───────────────────────────────

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let soul = self.soul_name();
        let branch = self.git_branch.as_ref().map(|b| format!(" · {b}")).unwrap_or_default();
        let fixed = 4 + width(&soul) + 2 + 2 + width(&branch);
        let room = (area.width as usize).saturating_sub(fixed + 1).max(8);
        let ws = super::text::truncate_left(&crate::paths::tilde(&self.conv.rt.paths.root), room);
        let mut left = vec![Span::styled(" EZ ", Style::new().fg(dark()).bg(theme::accent()).add_modifier(Modifier::BOLD)), Span::styled(format!(" {soul} "), bold(theme::soul())), Span::styled("· ", fg(theme::faint())), Span::styled(ws, fg(theme::dim()))];
        if !branch.is_empty() {
            left.push(Span::styled(branch, fg(theme::faint())));
        }
        let lw: usize = left.iter().map(|s| width(&s.content)).sum();
        let title = if self.conv.meta.title.is_empty() { String::new() } else { truncate(&self.conv.meta.title, (area.width as usize).saturating_sub(lw + 4)) };
        let tw = width(&title);
        let pad = (area.width as usize).saturating_sub(lw + tw + 1);
        left.push(Span::raw(" ".repeat(pad)));
        left.push(Span::styled(title, italic(theme::faint())));
        f.render_widget(Paragraph::new(Line::from(left)), area);
    }

    // ───────────────────────────── transcript ─────────────────────────────

    fn draw_transcript(&mut self, f: &mut Frame, area: Rect) {
        let w = area.width.saturating_sub(1) as usize;
        let h = area.height as usize;
        self.view_h = h;
        let (verbose, tick) = (self.verbose, self.tick);
        let heights: Vec<usize> = self.entries.iter_mut().map(|e| e.lines(w, verbose, tick).len()).collect();
        let total: usize = heights.iter().sum();
        if self.scroll > 0 && total > self.last_total {
            self.scroll += total - self.last_total;
        }
        self.last_total = total;
        self.scroll = self.scroll.min(total.saturating_sub(h));
        let end = total - self.scroll;
        let start = end.saturating_sub(h);
        let mut lines: Vec<Line<'static>> = Vec::with_capacity(h);
        let mut idx = 0;
        for (e, hgt) in self.entries.iter_mut().zip(heights) {
            if idx + hgt <= start {
                idx += hgt;
                continue;
            }
            if idx >= end {
                break;
            }
            let ls = e.lines(w, verbose, tick);
            let from = start.saturating_sub(idx).min(ls.len());
            let to = (end - idx).min(ls.len());
            lines.extend_from_slice(&ls[from..to]);
            idx += hgt;
        }
        let inner = Rect { x: area.x, y: area.y, width: area.width.saturating_sub(1), height: area.height };
        f.render_widget(Paragraph::new(lines), inner);
        if self.scroll > 0 {
            let label = format!(" ↓ {} more lines · end to follow ", self.scroll);
            let lw = width(&label) as u16;
            if lw + 2 < area.width {
                let r = Rect { x: area.x + area.width - lw - 1, y: area.y + area.height.saturating_sub(1), width: lw, height: 1 };
                f.render_widget(Paragraph::new(Line::from(Span::styled(label, Style::new().fg(dark()).bg(theme::accent())))), r);
            }
            // Scroll position on the right edge.
            if total > h && h > 2 {
                let pos = ((total - end) * (h - 1)) / total.saturating_sub(h).max(1);
                let y = area.y + (h - 1 - pos.min(h - 1)) as u16;
                f.render_widget(Paragraph::new(Span::styled("┃", fg(theme::dim()))), Rect { x: area.x + area.width - 1, y, width: 1, height: 1 });
            }
        }
    }

    // ─────────────────────────────── todos ───────────────────────────────

    fn todo_height(&self, screen_h: usize) -> usize {
        if !self.show_todos || self.todos.is_empty() {
            return 0;
        }
        if self.todos.iter().all(|t| t.status == TodoStatus::Done) {
            return 0;
        }
        (self.todos.len().min(8) + 1).min(screen_h / 4).max(2)
    }

    fn draw_todos(&self, f: &mut Frame, area: Rect) {
        if area.height == 0 {
            return;
        }
        let done = self.todos.iter().filter(|t| t.status == TodoStatus::Done).count();
        let rows = area.height as usize - 1;
        let first_open = self.todos.iter().position(|t| t.status != TodoStatus::Done).unwrap_or(0);
        let start = first_open.saturating_sub(1).min(self.todos.len().saturating_sub(rows));
        let mut lines = vec![Line::from(vec![Span::styled("  ▸ Tasks ", bold(theme::accent())), Span::styled(format!("{done}/{}", self.todos.len()), fg(theme::dim())), Span::styled("  ctrl+t hide", fg(theme::faint()))])];
        let w = area.width as usize;
        for t in self.todos.iter().skip(start).take(rows) {
            let (mark, ms, ts) = match t.status {
                TodoStatus::Done => ("✓", fg(theme::ok()), Style::new().fg(theme::faint()).add_modifier(Modifier::CROSSED_OUT)),
                TodoStatus::InProgress => ("▸", bold(theme::accent()), bold(theme::text())),
                TodoStatus::Pending => ("○", fg(theme::faint()), fg(theme::dim())),
            };
            lines.push(Line::from(vec![Span::styled(format!("    {mark} "), ms), Span::styled(truncate(&t.content.replace('\n', " "), w.saturating_sub(7)), ts)]));
        }
        f.render_widget(Paragraph::new(lines), area);
    }

    // ────────────────────────────── activity ──────────────────────────────

    fn draw_activity(&self, f: &mut Frame, area: Rect) {
        let mut spans: Vec<Span<'static>> = vec![Span::raw(" ")];
        if self.busy.is_some() && !self.overlay.is_empty() {
            spans.push(Span::styled("● ", fg(theme::warn())));
            spans.push(Span::styled(format!("{} is waiting for you", self.soul_name()), bold(theme::warn())));
            spans.push(Span::styled("  · answer below · esc declines", fg(theme::faint())));
        } else if let Some(b) = &self.busy {
            let verb = if b.thinking { "Thinking" } else { b.verb };
            spans.push(Span::styled(format!("{} ", SPINNER[self.tick % SPINNER.len()]), fg(theme::accent())));
            // A soft shimmer that sweeps across the verb.
            let chars: Vec<char> = format!("{verb}…").chars().collect();
            let n = chars.len() as f32;
            let phase = (self.tick % 24) as f32 / 24.0 * (n + 6.0) - 3.0;
            for (i, c) in chars.iter().enumerate() {
                let d = ((i as f32 - phase).abs() / 3.0).min(1.0);
                spans.push(Span::styled(c.to_string(), Style::new().fg(theme::mix(theme::CORAL, theme::GOLD, d)).add_modifier(Modifier::BOLD)));
            }
            let mut info = vec![blocks::fmt_dur(b.started.elapsed())];
            let out = self.turn_used.chat.output;
            if out > 0 {
                info.push(format!("↓ {}", crate::llm::tokens_short(out)));
            }
            let queued = crate::rt::lock(&self.conv.ctl.inbox).len();
            if queued > 0 {
                info.push(format!("{queued} queued"));
            }
            info.push("esc to interrupt".into());
            spans.push(Span::styled(format!("  {}", info.join(" · ")), fg(theme::faint())));
        } else if self.bang_running > 0 {
            spans.push(Span::styled(format!("{} ", SPINNER[self.tick % SPINNER.len()]), fg(theme::accent())));
            spans.push(Span::styled("running your command · esc to stop", fg(theme::dim())));
        }
        if let Some((msg, _)) = &self.flash {
            if self.busy.is_some() || self.bang_running > 0 {
                spans.push(Span::styled("  ·  ", fg(theme::faint())));
            }
            spans.push(Span::styled(msg.clone(), italic(theme::info())));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    // ─────────────────────────────── input ───────────────────────────────

    fn input_height(&self, w: usize) -> usize {
        let tw = w.saturating_sub(4 + 2).max(4);
        let (rows, _) = self.input.layout(tw);
        rows.len().clamp(1, MAX_INPUT_ROWS) + 2
    }

    fn draw_input(&self, f: &mut Frame, area: Rect) {
        let mode = self.conv.ctl.mode();
        let color = mode_color(mode);
        let border = if self.is_busy() { theme::border() } else { theme::mix((64, 68, 90), match mode {
            Mode::Auto => (132, 204, 122),
            Mode::Ask => (232, 182, 92),
            Mode::Plan => (118, 196, 228),
        }, 0.45) };
        let block = Block::bordered().border_type(BorderType::Rounded).border_style(fg(border));
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.width < 4 || inner.height == 0 {
            return;
        }
        let x0 = inner.x + 1;
        let tw = inner.width.saturating_sub(3) as usize;
        let prompt = Span::styled("❯ ", bold(color));
        if self.input.is_empty() {
            let compacting = self.busy.as_ref().is_some_and(|b| b.compacting);
            let hint = if compacting { "Compacting the conversation…".to_string() } else if self.is_busy() { format!("Message {} — it will see it at the next step…", self.soul_name()) } else { format!("Message {}…   / commands · ! shell · shift+tab mode", self.soul_name()) };
            let line = Line::from(vec![prompt, Span::styled(truncate(&hint, tw), italic(theme::faint()))]);
            f.render_widget(Paragraph::new(line), Rect { x: x0, y: inner.y, width: inner.width - 1, height: 1 });
            f.set_cursor_position((x0 + 2, inner.y));
            return;
        }
        let (rows, (cr, cc)) = self.input.layout(tw);
        let h = inner.height as usize;
        let top = if cr >= h { cr + 1 - h } else { 0 };
        let mut lines = Vec::new();
        for (i, (s, e)) in rows.iter().enumerate().skip(top).take(h) {
            let lead = if i == 0 { prompt.clone() } else { Span::raw("  ") };
            lines.push(Line::from(vec![lead, Span::styled(self.input.text[*s..*e].to_string(), fg(theme::text()))]));
        }
        f.render_widget(Paragraph::new(lines), Rect { x: x0, y: inner.y, width: inner.width - 1, height: inner.height });
        f.set_cursor_position((x0 + 2 + cc as u16, inner.y + (cr - top) as u16));
    }

    // ───────────────────────────── overlays ─────────────────────────────

    fn overlay_view(&self, o: &Overlay, w: usize) -> OverlayView {
        let soul = self.soul_name();
        let opt = |i: usize, sel: usize, label: String| -> Line<'static> {
            if i == sel {
                Line::from(vec![Span::styled("❯ ", bold(theme::accent())), Span::styled(format!("{}. {label}", i + 1), bold(theme::text()))])
            } else {
                Line::from(vec![Span::raw("  "), Span::styled(format!("{}. {label}", i + 1), fg(theme::dim()))])
            }
        };
        match o {
            Overlay::Approve { a, sel, note } => {
                let mut body = Vec::new();
                if a.diff.is_empty() {
                    // What matters can be at the end, or written so that a terminal hides it.
                    let all: Vec<&str> = a.body.lines().collect();
                    let left_out = format!("[… {} lines not shown …]", all.len().saturating_sub(15));
                    let lines: Vec<&str> = if all.len() <= 16 { all } else { all[..9].iter().copied().chain([left_out.as_str()]).chain(all[all.len() - 6..].iter().copied()).collect() };
                    for (i, l) in lines.into_iter().enumerate() {
                        let l: String = l.chars().map(|c| if c.is_ascii_control() && c != '\t' { char::from_u32(0x2400 + c as u32).unwrap_or('␡') } else { c }).collect();
                        let l = super::text::sanitize(&l);
                        let lead = if i == 0 { Span::styled("$ ", fg(theme::faint())) } else { Span::raw("  ") };
                        body.extend(hard_wrap(vec![Span::styled(l, bold(theme::text()))], w, vec![lead], vec![Span::raw("  ")], None));
                    }
                } else {
                    body.push(Line::from(Span::styled(a.body.clone(), bold(theme::text()))));
                    body.extend(blocks::diff_lines(&a.diff, w, 18));
                }
                if !a.reason.is_empty() {
                    body.extend(wrap(vec![Span::styled(a.reason.clone(), fg(theme::warn()))], w, vec![Span::styled("▲ ", fg(theme::warn()))], vec![Span::raw("  ")]));
                }
                let mut labels = vec!["Yes".to_string()];
                if let Some(t) = &a.turn {
                    labels.push(format!("Yes, {t}"));
                }
                if let Some(al) = &a.always {
                    labels.push(format!("Yes, {al}"));
                }
                labels.push(format!("No, and tell {soul} what to do instead"));
                let shown_sel = if note.is_some() { usize::MAX } else { *sel };
                let mut options: Vec<Line<'static>> = labels.into_iter().enumerate().map(|(i, l)| opt(i, shown_sel, l)).collect();
                let mut cursor = None;
                if let Some(n) = note {
                    let last = options.len() - 1;
                    let label = format!("{}. ", last + 1);
                    let shown = n.text.clone();
                    options[last] = Line::from(vec![Span::styled("❯ ", bold(theme::accent())), Span::styled(label.clone(), bold(theme::text())), Span::styled(shown, fg(theme::text()))]);
                    cursor = Some((last, 2 + width(&label) + width(&n.text[..n.cursor])));
                    if n.text.is_empty() {
                        options[last].spans.push(Span::styled("type what to do instead, enter to send", italic(theme::faint())));
                    }
                }
                let footer = if note.is_some() { "enter send · esc back".into() } else {
                    let (s, al) = (if a.turn.is_some() { "s this turn · " } else { "" }, if a.always.is_some() { "a always · " } else { "" });
                    format!("y allow once · {s}{al}n deny · ↑↓ enter")
                };
                OverlayView { title: a.title.clone(), color: theme::warn(), body, options, footer, cursor }
            }
            Overlay::Ask { q, sel, custom } => {
                // As Markdown: a plan has headings, lists and tables.
                let body = super::markdown::render(&q.question, w);
                let mut options: Vec<Line<'static>> = q.options.iter().enumerate().map(|(i, l)| opt(i, *sel, l.clone())).collect();
                let i = q.options.len();
                let label = format!("{}. ", i + 1);
                let selected = *sel == i;
                let lead = if selected { Span::styled("❯ ", bold(theme::accent())) } else { Span::raw("  ") };
                let mut line = vec![lead, Span::styled(label.clone(), if selected { bold(theme::text()) } else { fg(theme::dim()) })];
                if custom.text.is_empty() {
                    line.push(Span::styled(if q.options.is_empty() { "type your answer" } else { "something else — type it" }, italic(theme::faint())));
                } else {
                    line.push(Span::styled(custom.text.clone(), fg(theme::text())));
                }
                options.push(Line::from(line));
                let cursor = selected.then(|| (i, 2 + width(&label) + width(&custom.text[..custom.cursor])));
                OverlayView { title: format!("{soul} asks"), color: theme::soul(), body, options, footer: "enter answer · esc skip".into(), cursor }
            }
            Overlay::Pick { title, items, sel, filter, .. } => {
                let vis = filtered(items, &filter.text);
                let mut body = vec![Line::from(vec![Span::styled("filter ", fg(theme::faint())), Span::styled(filter.text.clone(), fg(theme::text()))])];
                if vis.is_empty() {
                    body.push(Line::from(Span::styled("no matches", italic(theme::faint()))));
                }
                let max_rows = 12usize;
                let start = sel.saturating_sub(max_rows - 1);
                let mut options = Vec::new();
                let label_w = vis.iter().map(|&i| width(&items[i].label)).max().unwrap_or(0).min(w.saturating_sub(24).max(10));
                for (k, &i) in vis.iter().enumerate().skip(start).take(max_rows) {
                    let it = &items[i];
                    let selected = k == *sel;
                    let label = truncate(&it.label, label_w);
                    let pad = label_w.saturating_sub(width(&label));
                    let lead = if selected { Span::styled("❯ ", bold(theme::accent())) } else { Span::raw("  ") };
                    options.push(Line::from(vec![lead, Span::styled(format!("{label}{}", " ".repeat(pad)), if selected { bold(theme::text()) } else { fg(theme::text()) }), Span::styled(format!("  {}", truncate(&it.detail, w.saturating_sub(label_w + 4))), fg(theme::faint()))]));
                }
                let cursor = Some((usize::MAX, 7 + width(&filter.text[..filter.cursor])));
                OverlayView { title: title.clone(), color: theme::accent(), body, options, footer: format!("{} · type to filter · enter · esc", vis.len()), cursor }
            }
            Overlay::Plugins { rows, sel, ask } => {
                let max_rows = 12usize;
                let start = sel.saturating_sub(max_rows - 1);
                // Its versions, and whether there's a newer one.
                let version = |p: &crate::plugins::Listed| match self.newer.get(&p.name).filter(|n| n.than == p.hash) {
                    Some(n) => (format!("{} → {} ● update", n.from, n.to), theme::warn()),
                    None => (p.version.clone(), theme::dim()),
                };
                let name_w = rows.iter().map(|p| width(&plain(&p.name))).max().unwrap_or(0).min(24);
                let version_w = rows.iter().map(|p| width(&version(p).0)).max().unwrap_or(0);
                let fit = |s: &str, w: usize| {
                    let s = truncate(s, w);
                    let pad = w.saturating_sub(width(&s));
                    format!("{s}{}  ", " ".repeat(pad))
                };
                let mut options: Vec<Line<'static>> = rows.iter().enumerate().skip(start).take(max_rows).map(|(i, p)| {
                    let lead = if i == *sel { Span::styled("❯ ", bold(theme::accent())) } else { Span::raw("  ") };
                    let circle = if p.status == Status::On { Span::styled("● ", fg(theme::ok())) } else { Span::styled("○ ", fg(theme::faint())) };
                    let about = match &p.status {
                        Status::On | Status::Off => format!("{} · {}", p.reach, p.description),
                        Status::Changed => format!("changed, so it's off · {}", p.reach),
                        Status::Broken(e) => format!("broken · {e}"),
                    };
                    let (v, color) = version(p);
                    Line::from(vec![lead, circle, Span::styled(fit(&plain(&p.name), name_w), if i == *sel { bold(theme::text()) } else { fg(theme::text()) }), Span::styled(fit(&v, version_w), fg(color)), Span::styled(truncate(&about, w.saturating_sub(name_w + version_w + 8)), fg(theme::faint()))])
                }).collect();
                if rows.is_empty() {
                    options.push(Line::from(Span::styled("no plugins yet · a adds one", italic(theme::faint()))));
                }
                let mut cursor = None;
                let footer = match ask {
                    None => "enter on/off · a add · u update · r remove · esc",
                    Some(PluginAsk::Add(i)) => {
                        options.push(Line::default());
                        cursor = Some((options.len(), 2 + width(&i.text[..i.cursor])));
                        let text = if i.text.is_empty() { Span::styled("paste its GitHub address, or type a folder", italic(theme::faint())) } else { Span::styled(i.text.clone(), fg(theme::text())) };
                        options.push(Line::from(vec![Span::styled("+ ", bold(theme::accent())), text]));
                        "enter add · esc back"
                    }
                    Some(PluginAsk::Remove) => {
                        let p = rows.get(*sel);
                        let only = if p.is_some_and(|p| p.downloaded) { "" } else { " This may be your only copy." };
                        options.push(Line::default());
                        options.extend(wrap(vec![Span::styled(format!("Remove {}? This turns it off and deletes its files.{only}", p.map(|p| plain(&p.name)).unwrap_or_default()), bold(theme::err()))], w, vec![], vec![]));
                        "y remove · any other key keeps it"
                    }
                };
                OverlayView { title: "Plugins".into(), color: theme::accent(), body: vec![], options, footer: footer.into(), cursor }
            }
        }
    }

    fn draw_overlay(&self, f: &mut Frame, area: Rect, v: OverlayView) {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(fg(v.color))
            .title(Line::from(vec![Span::styled(" ", fg(v.color)), Span::styled(v.title.clone(), bold(v.color)), Span::raw(" ")]))
            .title_bottom(Line::from(Span::styled(format!(" {} ", v.footer), fg(theme::faint()))).right_aligned());
        let inner = block.inner(area);
        f.render_widget(Clear, area);
        f.render_widget(block, area);
        let h = inner.height as usize;
        let need_opts = v.options.len();
        let room_body = h.saturating_sub(need_opts + usize::from(!v.body.is_empty()));
        let mut lines: Vec<Line<'static>> = Vec::new();
        let body_len = v.body.len();
        if body_len > room_body {
            let keep = room_body.saturating_sub(1);
            lines.extend(v.body.iter().take(keep).cloned());
            lines.push(Line::from(Span::styled(format!("… {} more lines", body_len - keep), fg(theme::faint()))));
        } else {
            lines.extend(v.body.iter().cloned());
        }
        if !v.body.is_empty() {
            lines.push(Line::default());
        }
        let opts_top = lines.len();
        lines.extend(v.options);
        let x = inner.x + 1;
        f.render_widget(Paragraph::new(lines), Rect { x, y: inner.y, width: inner.width.saturating_sub(1), height: inner.height });
        if let Some((row, col)) = v.cursor {
            let y = if row == usize::MAX { inner.y } else { inner.y + (opts_top + row).min(h.saturating_sub(1)) as u16 };
            let cx = (x as usize + col).min((inner.x + inner.width).saturating_sub(1) as usize) as u16;
            f.set_cursor_position((cx, y));
        }
    }

    // ────────────────────────────── palette ──────────────────────────────

    fn draw_palette(&self, f: &mut Frame, body: Rect) {
        let pal = self.palette();
        if pal.is_empty() || body.height < 4 {
            return;
        }
        let rows = pal.len().min(10).min(body.height as usize - 2);
        let sel = self.palette_sel.min(pal.len() - 1);
        let start = sel.saturating_sub(rows - 1);
        let w = (body.width as usize).clamp(30, 76);
        let r = Rect { x: body.x + 1, y: body.y + body.height - rows as u16 - 2, width: w as u16 - 2, height: rows as u16 + 2 };
        let block = Block::bordered().border_type(BorderType::Rounded).border_style(fg(theme::border()));
        let inner = block.inner(r);
        f.render_widget(Clear, r);
        f.render_widget(block, r);
        let cw = pal.iter().map(|(c, _)| width(c)).max().unwrap_or(8) + 2;
        let lines: Vec<Line<'static>> = pal
            .iter()
            .enumerate()
            .skip(start)
            .take(rows)
            .map(|(i, (c, d))| {
                let style = if i == sel { Style::new().bg(theme::sel_bg()) } else { Style::new() };
                let desc = truncate(d, (inner.width as usize).saturating_sub(cw + 2));
                let pad = (inner.width as usize).saturating_sub(cw + 1 + width(&desc));
                Line::from(vec![Span::styled(format!(" {c:<cw$}"), style.fg(if i == sel { theme::accent() } else { theme::text() }).add_modifier(Modifier::BOLD)), Span::styled(desc, style.fg(theme::dim())), Span::styled(" ".repeat(pad), style)])
            })
            .collect();
        f.render_widget(Paragraph::new(lines), inner);
    }

    // ─────────────────────────────── status ───────────────────────────────

    fn draw_status(&self, f: &mut Frame, area: Rect) {
        let mode = self.conv.ctl.mode();
        let bg = theme::panel_bg();
        let base = Style::new().bg(bg);
        let sep = Span::styled("  ", base);
        let mut left = vec![Span::styled(format!(" {} ", mode.label().to_uppercase()), Style::new().fg(dark()).bg(mode_color(mode)).add_modifier(Modifier::BOLD)), sep.clone()];
        let sb = &self.conv.rt.sandbox;
        let (sb_label, sb_color) = if sb.active() { (format!("◆ {}", sb.backend.label()), theme::ok()) } else { ("◇ no sandbox".to_string(), theme::warn()) };
        left.push(Span::styled(sb_label, base.fg(sb_color)));
        left.push(sep.clone());
        left.push(Span::styled(self.conv.cfg.model.clone(), base.fg(theme::text())));
        if let Some(e) = &self.conv.cfg.reasoning_effort {
            left.push(Span::styled(format!(" ({e})"), base.fg(theme::dim())));
        }
        left.push(sep.clone());
        // Context gauge.
        let used = if self.last_prompt > 0 { self.last_prompt as usize } else { self.ctx_estimate };
        let total = crate::llm::ezllm::context(&self.conv.cfg).max(1);
        let pct = (used * 100 / total).min(100);
        let limit_pct = crate::llm::Limits::of(&self.conv.cfg).compact_tokens * 100 / total;
        let color = if pct + 15 < limit_pct { theme::ok() } else if pct < limit_pct { theme::warn() } else { theme::err() };
        let cells = 10;
        let filled = ((used * cells + total / 2) / total).min(cells);
        left.push(Span::styled("ctx ", base.fg(theme::dim())));
        left.push(Span::styled("━".repeat(filled), base.fg(color)));
        left.push(Span::styled("─".repeat(cells - filled), base.fg(theme::border())));
        let label = if used == 0 { format!(" {}", crate::llm::usage::context_label(total)) } else { format!(" {}/{} · {pct}%", crate::llm::tokens_short(used as u64), crate::llm::usage::context_label(total)) };
        left.push(Span::styled(label, base.fg(theme::dim())));
        let (tin, tout) = (self.totals.0 + self.turn_used.chat.input, self.totals.1 + self.turn_used.chat.output);
        if tin + tout > 0 {
            left.push(sep.clone());
            left.push(Span::styled(format!("↑{} ↓{}", crate::llm::tokens_short(tin), crate::llm::tokens_short(tout)), base.fg(theme::dim())));
        }
        let right_text = if self.is_busy() { "esc interrupt · ctrl+o details ".to_string() } else if self.scroll > 0 { "pgup/pgdn scroll · ctrl+end bottom ".into() } else { "/help · ctrl+o details ".into() };
        let lw: usize = left.iter().map(|s| width(&s.content)).sum();
        let rw = width(&right_text);
        let total_w = area.width as usize;
        if lw + rw < total_w {
            left.push(Span::styled(" ".repeat(total_w - lw - rw), base));
            left.push(Span::styled(right_text, base.fg(theme::faint())));
        } else if lw < total_w {
            left.push(Span::styled(" ".repeat(total_w - lw), base));
        }
        f.render_widget(Paragraph::new(Line::from(left)).style(base), area);
    }
}
