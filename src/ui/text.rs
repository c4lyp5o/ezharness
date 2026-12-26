//! Display-width aware text helpers: sanitizing, wrapping, padding.
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

pub fn cw(c: char) -> usize {
    UnicodeWidthChar::width(c).unwrap_or(0)
}

/// Tabs → spaces, control characters dropped (they would corrupt the screen).
pub fn sanitize(s: &str) -> String {
    if !s.chars().any(|c| c.is_control()) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '\t' => out.push_str("    "),
            '\n' => out.push('\n'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

pub fn line_width(spans: &[Span]) -> usize {
    spans.iter().map(|s| width(&s.content)).sum()
}

/// Truncate to `max` columns, adding `…` when cut.
pub fn truncate(s: &str, max: usize) -> String {
    if width(s) <= max {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let x = cw(c);
        if w + x + 1 > max {
            break;
        }
        out.push(c);
        w += x;
    }
    out.push('…');
    out
}

/// Truncate from the left (`…/tail`), for paths whose end matters most.
pub fn truncate_left(s: &str, max: usize) -> String {
    if width(s) <= max {
        return s.to_string();
    }
    let mut tail: Vec<char> = Vec::new();
    let mut w = 1;
    for c in s.chars().rev() {
        let x = cw(c);
        if w + x > max {
            break;
        }
        tail.push(c);
        w += x;
    }
    std::iter::once('…').chain(tail.into_iter().rev()).collect()
}

/// Word-wrap styled spans to `width` columns. `first` prefixes the first
/// row and `rest` every continuation row (gutters, bullets, indents).
/// Words may span several styles (`**bold**,` or `` `code`) ``): breaks
/// happen only at spaces, or inside a word longer than a whole row.
pub fn wrap(spans: Vec<Span<'static>>, width_total: usize, first: Vec<Span<'static>>, rest: Vec<Span<'static>>) -> Vec<Line<'static>> {
    #[derive(Default)]
    struct Word {
        body: Vec<(String, Style)>,
        space: Vec<(String, Style)>,
    }
    fn add(v: &mut Vec<(String, Style)>, c: char, st: Style) {
        match v.last_mut() {
            Some(last) if last.1 == st => last.0.push(c),
            _ => v.push((c.to_string(), st)),
        }
    }
    let mut words: Vec<Word> = Vec::new();
    for span in &spans {
        for c in span.content.chars() {
            if c == ' ' {
                if words.is_empty() {
                    words.push(Word::default());
                }
                add(&mut words.last_mut().expect("word").space, c, span.style);
            } else {
                if words.last().is_none_or(|w| !w.space.is_empty()) {
                    words.push(Word::default());
                }
                add(&mut words.last_mut().expect("word").body, c, span.style);
            }
        }
    }
    let pw_rest = line_width(&rest);
    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut cur: Vec<Span<'static>> = first.clone();
    let mut cur_w = 0usize;
    let mut avail = width_total.saturating_sub(line_width(&first)).max(1);
    let mut pending: Vec<(String, Style)> = Vec::new();
    let mut pending_w = 0usize;
    let new_row = |rows: &mut Vec<Line<'static>>, cur: &mut Vec<Span<'static>>, cur_w: &mut usize, avail: &mut usize| {
        rows.push(Line::from(std::mem::replace(cur, rest.clone())));
        *cur_w = 0;
        *avail = width_total.saturating_sub(pw_rest).max(1);
    };
    for (i, w) in words.into_iter().enumerate() {
        let bw: usize = w.body.iter().map(|(s, _)| width(s)).sum();
        let sw: usize = w.space.iter().map(|(s, _)| width(s)).sum();
        if bw == 0 {
            // Leading indentation.
            if i == 0 {
                let mut room = avail;
                for (s, st) in w.space {
                    let n = width(&s).min(room);
                    room -= n;
                    cur.push(Span::styled(" ".repeat(n), st));
                    cur_w += n;
                }
            }
            continue;
        }
        if cur_w > 0 {
            if cur_w + pending_w + bw <= avail {
                cur.extend(pending.drain(..).map(|(s, st)| Span::styled(s, st)));
                cur_w += pending_w;
            } else {
                new_row(&mut rows, &mut cur, &mut cur_w, &mut avail);
            }
        }
        pending.clear();
        if bw <= avail.saturating_sub(cur_w) {
            cur.extend(w.body.into_iter().map(|(s, st)| Span::styled(s, st)));
            cur_w += bw;
        } else {
            for (s, st) in w.body {
                let mut piece = String::new();
                for c in s.chars() {
                    let x = cw(c);
                    if cur_w + x > avail && cur_w > 0 {
                        if !piece.is_empty() {
                            cur.push(Span::styled(std::mem::take(&mut piece), st));
                        }
                        new_row(&mut rows, &mut cur, &mut cur_w, &mut avail);
                    }
                    piece.push(c);
                    cur_w += x;
                }
                if !piece.is_empty() {
                    cur.push(Span::styled(piece, st));
                }
            }
        }
        pending = w.space;
        pending_w = sw;
    }
    rows.push(Line::from(cur));
    rows
}

/// Hard-wrap (by characters) a single styled line — for code and logs where
/// word wrapping would mislead. Continuation rows get `rest` as prefix.
pub fn hard_wrap(spans: Vec<Span<'static>>, width_total: usize, first: Vec<Span<'static>>, rest: Vec<Span<'static>>, pad_style: Option<Style>) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    let mut cur = first.clone();
    let mut cur_w = line_width(&first);
    for span in spans {
        let style = span.style;
        let mut piece = String::new();
        for c in span.content.chars() {
            let x = cw(c);
            if cur_w + x > width_total && cur_w > line_width(&rest) {
                if !piece.is_empty() {
                    cur.push(Span::styled(std::mem::take(&mut piece), style));
                }
                if let Some(ps) = pad_style {
                    cur.push(Span::styled(" ".repeat(width_total.saturating_sub(cur_w)), ps));
                }
                rows.push(Line::from(std::mem::take(&mut cur)));
                cur = rest.clone();
                cur_w = line_width(&rest);
            }
            piece.push(c);
            cur_w += x;
        }
        if !piece.is_empty() {
            cur.push(Span::styled(piece, style));
        }
    }
    if let Some(ps) = pad_style {
        cur.push(Span::styled(" ".repeat(width_total.saturating_sub(cur_w)), ps));
    }
    rows.push(Line::from(cur));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(l: &Line) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn wraps_words_with_prefixes() {
        let rows = wrap(vec![Span::raw("the quick brown fox jumps over the lazy dog")], 16, vec![Span::raw("- ")], vec![Span::raw("  ")]);
        let text: Vec<String> = rows.iter().map(plain).collect();
        assert!(text.iter().all(|r| width(r) <= 16), "{text:?}");
        assert!(text[0].starts_with("- the"));
        assert!(text[1].starts_with("  "));
        assert_eq!(text.join(" ").split_whitespace().filter(|w| *w != "-").count(), 9);
    }

    #[test]
    fn words_spanning_styles_stay_together() {
        let bold = Style::new().add_modifier(ratatui::style::Modifier::BOLD);
        let rows = wrap(vec![Span::raw("see the "), Span::styled("pytest", bold), Span::raw("), then go")], 14, vec![], vec![]);
        let text: Vec<String> = rows.iter().map(plain).collect();
        assert_eq!(text, vec!["see the", "pytest), then", "go"]);
        let rows = wrap(vec![Span::raw("  indented text")], 40, vec![], vec![]);
        assert_eq!(plain(&rows[0]), "  indented text");
    }

    #[test]
    fn breaks_long_words_and_wide_chars() {
        let rows = wrap(vec![Span::raw("aaaaaaaaaaaaaaaaaaaaaaaaa")], 10, vec![], vec![]);
        assert!(rows.len() >= 3);
        assert!(rows.iter().all(|r| width(&plain(r)) <= 10));
        let rows = wrap(vec![Span::raw("日本語のテキストです")], 6, vec![], vec![]);
        assert!(rows.iter().all(|r| width(&plain(r)) <= 6));
    }

    #[test]
    fn sanitize_and_truncate() {
        assert_eq!(sanitize("a\tb\x1b[31m"), "a    b[31m");
        assert_eq!(truncate("hello world", 6), "hello…");
        assert_eq!(truncate_left("/a/b/project", 9), "…/project");
        let rows = hard_wrap(vec![Span::raw("0123456789abc")], 5, vec![], vec![], None);
        assert_eq!(rows.len(), 3);
    }
}
