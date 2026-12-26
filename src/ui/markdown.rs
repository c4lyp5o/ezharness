//! Markdown → styled terminal lines: headings, lists, task lists, quotes,
//! rules, tables, fenced code with light syntax highlighting, and inline
//! bold / italic / strikethrough / code / links. Works on partial text
//! while a reply is still streaming.
use super::text::{hard_wrap, sanitize, width, wrap};
use super::theme::{self, fg};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

pub fn render(src: &str, w: usize) -> Vec<Line<'static>> {
    let src = sanitize(src);
    let w = w.max(10);
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut code: Option<(String, Vec<String>)> = None;
    let mut fence = String::new();
    let mut table: Vec<String> = Vec::new();
    let mut blank = false;
    for raw in src.split('\n') {
        if let Some((lang, lines)) = code.as_mut() {
            let t = raw.trim_start();
            if t.starts_with(fence.as_str()) && t.trim_end().chars().all(|c| c == fence.chars().next().unwrap_or('`')) {
                code_block(lang, lines, w, &mut out);
                code = None;
            } else {
                lines.push(raw.to_string());
            }
            continue;
        }
        let t = raw.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            flush_table(&mut table, w, &mut out);
            let ch = t.chars().next().unwrap_or('`');
            let n = t.chars().take_while(|c| *c == ch).count();
            fence = std::iter::repeat_n(ch, n).collect();
            code = Some((t[n..].split_whitespace().next().unwrap_or("").to_lowercase(), Vec::new()));
            blank = false;
            continue;
        }
        if is_table_row(raw) {
            table.push(raw.to_string());
            continue;
        }
        flush_table(&mut table, w, &mut out);
        if raw.trim().is_empty() {
            if !blank && !out.is_empty() {
                out.push(Line::default());
            }
            blank = true;
            continue;
        }
        blank = false;
        block_line(raw, w, &mut out);
    }
    if let Some((lang, lines)) = code.take() {
        code_block(&lang, &lines, w, &mut out);
    }
    flush_table(&mut table, w, &mut out);
    while out.last().is_some_and(|l| l.spans.is_empty()) {
        out.pop();
    }
    out
}

fn block_line(raw: &str, w: usize, out: &mut Vec<Line<'static>>) {
    let base = fg(theme::text());
    let indent_cols = raw.len() - raw.trim_start().len();
    let t = raw.trim_start();
    // Headings
    let hashes = t.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) && t[hashes..].starts_with(' ') {
        let body = t[hashes..].trim().trim_end_matches('#').trim();
        let style = match hashes {
            1 => Style::new().fg(theme::accent()).add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            2 => Style::new().fg(theme::accent()).add_modifier(Modifier::BOLD),
            3 => Style::new().fg(theme::text()).add_modifier(Modifier::BOLD),
            _ => Style::new().fg(theme::dim()).add_modifier(Modifier::BOLD),
        };
        if !out.is_empty() && !out.last().is_some_and(|l| l.spans.is_empty()) {
            out.push(Line::default());
        }
        out.extend(wrap(inline(body, style), w, vec![], vec![]));
        return;
    }
    // Horizontal rule
    let compact: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() >= 3 && (compact.chars().all(|c| c == '-') || compact.chars().all(|c| c == '*') || compact.chars().all(|c| c == '_')) {
        out.push(Line::from(Span::styled("─".repeat(w.min(60)), fg(theme::faint()))));
        return;
    }
    // Block quote
    if let Some(q) = t.strip_prefix('>') {
        let q = q.strip_prefix(' ').unwrap_or(q);
        let style = Style::new().fg(theme::dim()).add_modifier(Modifier::ITALIC);
        let bar = vec![Span::styled("▎ ", fg(theme::faint()))];
        out.extend(wrap(inline(q, style), w, bar.clone(), bar));
        return;
    }
    // Lists
    let level = indent_cols / 2;
    let pad = "  ".repeat(level.min(6));
    if let Some((marker, body)) = list_item(t) {
        let (bullet, body, style) = match marker {
            Marker::Bullet => {
                if let Some(rest) = body.strip_prefix("[ ] ") {
                    ("☐ ".to_string(), rest, base)
                } else if let Some(rest) = body.strip_prefix("[x] ").or_else(|| body.strip_prefix("[X] ")) {
                    ("☑ ".to_string(), rest, Style::new().fg(theme::dim()).add_modifier(Modifier::CROSSED_OUT))
                } else {
                    (if level.is_multiple_of(2) { "• ".to_string() } else { "◦ ".to_string() }, body, base)
                }
            }
            Marker::Number(n) => (format!("{n}. "), body, base),
        };
        let bw = width(&bullet);
        let first = vec![Span::raw(pad.clone()), Span::styled(bullet, fg(theme::accent()))];
        let rest = vec![Span::raw(format!("{pad}{}", " ".repeat(bw)))];
        out.extend(wrap(inline(body, style), w, first, rest));
        return;
    }
    let lead = if indent_cols >= 4 { "    ".to_string() } else { String::new() };
    out.extend(wrap(inline(t, base), w, vec![Span::raw(lead.clone())], vec![Span::raw(lead)]));
}

enum Marker {
    Bullet,
    Number(String),
}

fn list_item(t: &str) -> Option<(Marker, &str)> {
    for b in ["- ", "* ", "+ "] {
        if let Some(rest) = t.strip_prefix(b) {
            return Some((Marker::Bullet, rest));
        }
    }
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty() && digits.len() <= 3 {
        let rest = &t[digits.len()..];
        if let Some(body) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return Some((Marker::Number(digits), body));
        }
    }
    None
}

/// Inline Markdown → spans over `base`.
pub fn inline(text: &str, base: Style) -> Vec<Span<'static>> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut buf = String::new();
    let (mut b, mut it, mut st) = (false, false, false);
    let style_of = |b: bool, it: bool, st: bool| {
        let mut s = base;
        if b {
            s = s.add_modifier(Modifier::BOLD);
        }
        if it {
            s = s.add_modifier(Modifier::ITALIC);
        }
        if st {
            s = s.add_modifier(Modifier::CROSSED_OUT);
        }
        s
    };
    let find = |from: usize, pat: &[char]| -> Option<usize> { (from..n.saturating_sub(pat.len() - 1)).find(|&k| chars[k..k + pat.len()] == *pat) };
    let mut i = 0;
    macro_rules! flush {
        () => {
            if !buf.is_empty() {
                spans.push(Span::styled(std::mem::take(&mut buf), style_of(b, it, st)));
            }
        };
    }
    while i < n {
        let c = chars[i];
        if c == '\\' && i + 1 < n && chars[i + 1].is_ascii_punctuation() {
            buf.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if c == '`' {
            let mut run = 0;
            while i + run < n && chars[i + run] == '`' {
                run += 1;
            }
            let pat: Vec<char> = std::iter::repeat_n('`', run).collect();
            if let Some(end) = find(i + run, &pat) {
                flush!();
                let inner: String = chars[i + run..end].iter().collect();
                let inner = if inner.starts_with(' ') && inner.ends_with(' ') && inner.len() > 2 { inner[1..inner.len() - 1].to_string() } else { inner };
                spans.push(Span::styled(inner, Style::new().fg(theme::number()).bg(theme::code_bg())));
                i = end + run;
                continue;
            }
            buf.extend(pat);
            i += run;
            continue;
        }
        if (c == '*' || c == '_') && i + 1 < n && chars[i + 1] == c {
            let pat = [c, c];
            // `my__name` is a name: underscores in a word are part of it.
            let in_word = c == '_' && i > 0 && chars[i - 1].is_alphanumeric();
            if b && !(in_word && chars.get(i + 2).is_some_and(|n| n.is_alphanumeric())) || !b && !in_word && find(i + 2, &pat).is_some() {
                flush!();
                b = !b;
                i += 2;
                continue;
            }
            if in_word {
                buf.extend(pat);
                i += 2;
                continue;
            }
        }
        if c == '~' && i + 1 < n && chars[i + 1] == '~' && (st || find(i + 2, &['~', '~']).is_some()) {
            flush!();
            st = !st;
            i += 2;
            continue;
        }
        if c == '*' || c == '_' {
            let prev = if i > 0 { chars[i - 1] } else { ' ' };
            let next = if i + 1 < n { chars[i + 1] } else { ' ' };
            let boundary_ok = c == '*' || (!prev.is_alphanumeric() || it) && (it || !next.is_whitespace());
            let opening = !it && !next.is_whitespace() && find(i + 1, &[c]).is_some();
            let closing = it && !prev.is_whitespace() && (c == '*' || !next.is_alphanumeric());
            if boundary_ok && (opening || closing) {
                flush!();
                it = !it;
                i += 1;
                continue;
            }
        }
        if c == '['
            && let Some(close) = find(i + 1, &[']'])
                && close + 1 < n && chars[close + 1] == '('
                    && let Some(end) = find(close + 2, &[')']) {
                        flush!();
                        let label: String = chars[i + 1..close].iter().collect();
                        let url: String = chars[close + 2..end].iter().collect();
                        spans.push(Span::styled(label.clone(), style_of(b, it, st).fg(theme::link()).add_modifier(Modifier::UNDERLINED)));
                        if !url.is_empty() && url != label && !url.starts_with('#') {
                            spans.push(Span::styled(format!(" ({url})"), fg(theme::faint())));
                        }
                        i = end + 1;
                        continue;
                    }
        buf.push(c);
        i += 1;
    }
    flush!();
    if spans.is_empty() {
        spans.push(Span::styled(String::new(), base));
    }
    spans
}

// ─────────────────────────── code blocks ───────────────────────────

fn code_block(lang: &str, lines: &[String], w: usize, out: &mut Vec<Line<'static>>) {
    let bg = theme::code_bg();
    let pad = Style::new().bg(bg);
    let label = if lang.is_empty() { "code".to_string() } else { lang.to_string() };
    let head = format!(" {label} ");
    out.push(Line::from(vec![Span::styled("▎", fg(theme::faint()).bg(bg)), Span::styled(head.clone(), Style::new().fg(theme::dim()).bg(bg).add_modifier(Modifier::ITALIC)), Span::styled(" ".repeat(w.saturating_sub(width(&head) + 1)), pad)]));
    let mut state = HlState::default();
    for l in lines {
        let spans: Vec<Span<'static>> = highlight(l, lang, &mut state).into_iter().map(|s| Span::styled(s.content.into_owned(), s.style.bg(bg))).collect();
        out.extend(hard_wrap(spans, w, vec![Span::styled("▎ ", fg(theme::faint()).bg(bg))], vec![Span::styled("▎ ", fg(theme::faint()).bg(bg))], Some(pad)));
    }
    if lines.is_empty() {
        out.push(Line::from(vec![Span::styled("▎", fg(theme::faint()).bg(bg)), Span::styled(" ".repeat(w.saturating_sub(1)), pad)]));
    }
}

#[derive(Default)]
pub struct HlState {
    in_block_comment: bool,
}

fn keywords(lang: &str) -> &'static [&'static str] {
    match lang {
        "rust" | "rs" => &["as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while", "Some", "None", "Ok", "Err"],
        "python" | "py" => &["and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except", "False", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return", "True", "try", "while", "with", "yield", "self"],
        "js" | "javascript" | "ts" | "typescript" | "jsx" | "tsx" | "mjs" | "cjs" => &["async", "await", "break", "case", "catch", "class", "const", "continue", "default", "delete", "do", "else", "export", "extends", "false", "finally", "for", "from", "function", "if", "import", "in", "instanceof", "interface", "let", "new", "null", "of", "return", "static", "super", "switch", "this", "throw", "true", "try", "type", "typeof", "undefined", "var", "void", "while", "yield", "enum", "implements", "private", "public", "readonly", "as"],
        "go" | "golang" => &["break", "case", "chan", "const", "continue", "default", "defer", "else", "fallthrough", "for", "func", "go", "goto", "if", "import", "interface", "map", "package", "range", "return", "select", "struct", "switch", "type", "var", "nil", "true", "false"],
        "sh" | "bash" | "shell" | "zsh" | "console" | "fish" => &["if", "then", "else", "elif", "fi", "for", "while", "do", "done", "case", "esac", "in", "function", "return", "export", "local", "readonly", "set", "unset", "echo", "cd", "exit", "source"],
        "c" | "cpp" | "c++" | "h" | "hpp" | "cc" | "java" | "kotlin" | "kt" | "swift" | "cs" | "csharp" | "scala" | "dart" => &["auto", "break", "case", "char", "class", "const", "continue", "default", "do", "double", "else", "enum", "extern", "false", "final", "float", "for", "fun", "func", "if", "import", "int", "interface", "let", "long", "namespace", "new", "null", "nullptr", "override", "package", "private", "protected", "public", "return", "short", "signed", "static", "struct", "switch", "template", "this", "throw", "true", "try", "catch", "typedef", "typename", "union", "unsigned", "using", "val", "var", "virtual", "void", "volatile", "while", "bool", "string"],
        "ruby" | "rb" => &["def", "end", "class", "module", "if", "elsif", "else", "unless", "while", "until", "for", "in", "do", "return", "yield", "begin", "rescue", "ensure", "raise", "true", "false", "nil", "self", "require", "attr_accessor", "puts"],
        "sql" => &["select", "from", "where", "insert", "into", "values", "update", "set", "delete", "create", "table", "drop", "alter", "join", "left", "right", "inner", "outer", "on", "group", "by", "order", "having", "limit", "and", "or", "not", "null", "as", "distinct", "union", "SELECT", "FROM", "WHERE", "INSERT", "INTO", "VALUES", "UPDATE", "SET", "DELETE", "CREATE", "TABLE", "DROP", "ALTER", "JOIN", "LEFT", "RIGHT", "INNER", "ON", "GROUP", "BY", "ORDER", "HAVING", "LIMIT", "AND", "OR", "NOT", "NULL", "AS", "DISTINCT", "UNION"],
        "lua" => &["and", "break", "do", "else", "elseif", "end", "false", "for", "function", "if", "in", "local", "nil", "not", "or", "repeat", "return", "then", "true", "until", "while"],
        "json" | "toml" | "yaml" | "yml" => &["true", "false", "null"],
        _ => &[],
    }
}

fn line_comment(lang: &str) -> &'static [&'static str] {
    match lang {
        "python" | "py" | "sh" | "bash" | "shell" | "zsh" | "fish" | "ruby" | "rb" | "yaml" | "yml" | "toml" | "makefile" | "make" | "dockerfile" | "r" | "perl" | "ini" | "conf" | "nix" => &["#"],
        "sql" | "lua" | "haskell" | "hs" => &["--"],
        "rust" | "rs" | "js" | "javascript" | "ts" | "typescript" | "jsx" | "tsx" | "go" | "golang" | "c" | "cpp" | "c++" | "h" | "hpp" | "cc" | "java" | "kotlin" | "kt" | "swift" | "cs" | "csharp" | "scala" | "dart" | "php" | "jsonc" | "zig" => &["//"],
        _ => &[],
    }
}

fn has_block_comments(lang: &str) -> bool {
    matches!(lang, "rust" | "rs" | "js" | "javascript" | "ts" | "typescript" | "jsx" | "tsx" | "go" | "golang" | "c" | "cpp" | "c++" | "h" | "hpp" | "cc" | "java" | "kotlin" | "kt" | "swift" | "cs" | "csharp" | "scala" | "dart" | "php" | "css" | "scss")
}

/// Light, line-based syntax highlighting.
pub fn highlight(line: &str, lang: &str, st: &mut HlState) -> Vec<Span<'static>> {
    let text = fg(theme::text());
    let lang = lang.trim();
    if matches!(lang, "diff" | "patch") {
        let s = if line.starts_with('+') && !line.starts_with("+++") {
            fg(theme::add_fg())
        } else if line.starts_with('-') && !line.starts_with("---") {
            fg(theme::del_fg())
        } else if line.starts_with("@@") {
            fg(theme::info())
        } else {
            fg(theme::dim())
        };
        return vec![Span::styled(line.to_string(), s)];
    }
    if (matches!(lang, "console" | "terminal") || (matches!(lang, "sh" | "bash" | "shell" | "zsh") && line.starts_with("$ ")))
        && let Some(rest) = line.strip_prefix("$ ") {
            let mut v = vec![Span::styled("$ ", fg(theme::faint()))];
            v.extend(highlight(rest, "bash", st));
            return v;
        }
    if keywords(lang).is_empty() && line_comment(lang).is_empty() && !matches!(lang, "json" | "html" | "xml" | "css") {
        return vec![Span::styled(line.to_string(), text)];
    }
    let kws = keywords(lang);
    let comments = line_comment(lang);
    let block = has_block_comments(lang);
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut i = 0;
    let push = |out: &mut Vec<Span<'static>>, s: String, style: Style| {
        if let Some(last) = out.last_mut()
            && last.style == style {
                last.content = format!("{}{}", last.content, s).into();
                return;
            }
        out.push(Span::styled(s, style));
    };
    let starts = |i: usize, pat: &str| -> bool {
        let p: Vec<char> = pat.chars().collect();
        i + p.len() <= n && chars[i..i + p.len()] == p[..]
    };
    while i < n {
        if st.in_block_comment {
            let mut j = i;
            while j < n && !starts(j, "*/") {
                j += 1;
            }
            let end = if j < n { j + 2 } else { n };
            push(&mut out, chars[i..end].iter().collect(), Style::new().fg(theme::comment()).add_modifier(Modifier::ITALIC));
            if j < n {
                st.in_block_comment = false;
            }
            i = end;
            continue;
        }
        let c = chars[i];
        if block && starts(i, "/*") {
            st.in_block_comment = true;
            continue;
        }
        if comments.iter().any(|p| starts(i, p)) {
            // `#` inside words (e.g. `a#b`) is rare enough to ignore.
            push(&mut out, chars[i..].iter().collect(), Style::new().fg(theme::comment()).add_modifier(Modifier::ITALIC));
            break;
        }
        let quote_ok = c == '"' || c == '`' || (c == '\'' && !matches!(lang, "rust" | "rs")) || (c == '\'' && matches!(lang, "rust" | "rs") && i + 2 < n && (chars[i + 2] == '\'' || (chars[i + 1] == '\\' && i + 3 < n && chars[i + 3] == '\'')));
        if quote_ok {
            let q = c;
            let mut j = i + 1;
            while j < n && chars[j] != q {
                if chars[j] == '\\' {
                    j += 1;
                }
                j += 1;
            }
            let end = (j + 1).min(n);
            let s: String = chars[i..end].iter().collect();
            // JSON keys: a string followed by ':'
            let rest = chars[end..].iter().find(|c| !c.is_whitespace());
            let style = if matches!(lang, "json" | "jsonc" | "yaml" | "yml") && rest == Some(&':') { fg(theme::type_()) } else { fg(theme::string()) };
            push(&mut out, s, style);
            i = end;
            continue;
        }
        if c.is_ascii_digit() && (i == 0 || !(chars[i - 1].is_alphanumeric() || chars[i - 1] == '_')) {
            let mut j = i;
            while j < n && (chars[j].is_ascii_alphanumeric() || chars[j] == '_' || chars[j] == '.') {
                j += 1;
            }
            push(&mut out, chars[i..j].iter().collect(), fg(theme::number()));
            i = j;
            continue;
        }
        if c.is_alphabetic() || c == '_' || (c == '@' && i + 1 < n && chars[i + 1].is_alphabetic()) {
            let mut j = i + 1;
            while j < n && (chars[j].is_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let word: String = chars[i..j].iter().collect();
            let next = chars[j..].iter().find(|c| !c.is_whitespace()).copied();
            let style = if kws.contains(&word.as_str()) {
                fg(theme::kw())
            } else if next == Some('(') || (next == Some('!') && matches!(lang, "rust" | "rs")) {
                fg(theme::func())
            } else if word.chars().next().is_some_and(|f| f.is_uppercase()) && !matches!(lang, "sql" | "sh" | "bash") {
                fg(theme::type_())
            } else if c == '@' {
                fg(theme::kw())
            } else {
                text
            };
            push(&mut out, word, style);
            i = j;
            continue;
        }
        let style = if "{}()[];,.:".contains(c) { fg(theme::dim()) } else if "=<>!&|+-*/%^~?".contains(c) { fg(theme::info()) } else { text };
        push(&mut out, c.to_string(), style);
        i += 1;
    }
    if out.is_empty() {
        out.push(Span::styled(String::new(), text));
    }
    out
}

// ───────────────────────────── tables ─────────────────────────────

fn is_table_row(raw: &str) -> bool {
    let t = raw.trim();
    t.starts_with('|') && t.len() > 1 && t[1..].contains('|')
}

fn cells(row: &str) -> Vec<String> {
    let t = row.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let t = t.strip_suffix('|').filter(|r| !r.ends_with('\\')).unwrap_or(t);
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_code = false;
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // `\|` is a literal pipe (also inside code spans, as in GFM).
            '\\' if chars.peek() == Some(&'|') => {
                cur.push('|');
                chars.next();
            }
            '`' => {
                in_code = !in_code;
                cur.push(c);
            }
            '|' if !in_code => out.push(std::mem::take(&mut cur).trim().to_string()),
            _ => cur.push(c),
        }
    }
    out.push(cur.trim().to_string());
    out
}

fn is_separator(cells: &[String]) -> bool {
    !cells.is_empty() && cells.iter().all(|c| !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':' | ' ')) && c.contains('-'))
}

fn plain_width(cell: &str) -> usize {
    inline(cell, Style::new()).iter().map(|s| width(&s.content)).sum()
}

fn longest_word(cell: &str) -> usize {
    cell.split_whitespace().map(width).max().unwrap_or(0)
}

/// Column widths that fit `avail`: natural widths when possible, else
/// shrink the wide columns (never below their longest word, capped).
fn fit_widths(natural: &[usize], words: &[usize], avail: usize) -> Option<Vec<usize>> {
    if natural.iter().sum::<usize>() <= avail {
        return Some(natural.to_vec());
    }
    let minw: Vec<usize> = natural.iter().zip(words).map(|(n, w)| (*n).min((*w).clamp(4, 14))).collect();
    let min_total: usize = minw.iter().sum();
    if min_total > avail {
        return None;
    }
    let mut widths = minw.clone();
    let deficit: Vec<usize> = natural.iter().zip(&minw).map(|(n, m)| n - m).collect();
    let total_def: usize = deficit.iter().sum();
    let extra = avail - min_total;
    for (k, d) in deficit.iter().enumerate() {
        widths[k] += (d * extra).checked_div(total_def).unwrap_or(0);
    }
    let mut left = avail.saturating_sub(widths.iter().sum());
    for k in 0..widths.len() {
        while left > 0 && widths[k] < natural[k] {
            widths[k] += 1;
            left -= 1;
        }
    }
    Some(widths)
}

fn flush_table(rows: &mut Vec<String>, w: usize, out: &mut Vec<Line<'static>>) {
    if rows.is_empty() {
        return;
    }
    let parsed: Vec<Vec<String>> = rows.drain(..).map(|r| cells(&r)).collect();
    let header_sep = parsed.len() > 1 && is_separator(&parsed[1]);
    let aligns: Vec<char> = if header_sep {
        parsed[1]
            .iter()
            .map(|c| match (c.starts_with(':'), c.ends_with(':')) {
                (true, true) => 'c',
                (false, true) => 'r',
                _ => 'l',
            })
            .collect()
    } else {
        vec![]
    };
    let mut body: Vec<&Vec<String>> = parsed.iter().enumerate().filter(|(i, _)| !(header_sep && *i == 1)).map(|(_, r)| r).collect();
    let mut header_sep = header_sep;
    if header_sep && body[0].iter().all(|c| c.is_empty()) {
        body.remove(0);
        header_sep = false;
    }
    let ncol = body.iter().map(|r| r.len()).max().unwrap_or(0);
    if ncol == 0 {
        return;
    }
    let mut natural = vec![0usize; ncol];
    let mut words = vec![0usize; ncol];
    for r in &body {
        for (k, c) in r.iter().enumerate() {
            natural[k] = natural[k].max(plain_width(c));
            words[k] = words[k].max(longest_word(c));
        }
    }
    let border = fg(theme::faint());
    let Some(widths) = fit_widths(&natural, &words, w.saturating_sub(3 * ncol + 1)) else {
        // Far too narrow for a grid: one row per item.
        for (ri, r) in body.iter().enumerate() {
            let mut spans = Vec::new();
            for (k, c) in r.iter().enumerate().filter(|(_, c)| !c.is_empty()) {
                if k > 0 && !spans.is_empty() {
                    spans.push(Span::styled(" · ", border));
                }
                let base = if header_sep && ri == 0 { Style::new().fg(theme::text()).add_modifier(Modifier::BOLD) } else { fg(theme::text()) };
                spans.extend(inline(c, base));
            }
            if !spans.is_empty() {
                out.extend(wrap(spans, w, vec![Span::styled("• ", fg(theme::accent()))], vec![Span::raw("  ")]));
            }
        }
        return;
    };
    let rule = |l: &str, m: &str, r: &str| {
        let mut s = String::from(l);
        for (k, wd) in widths.iter().enumerate() {
            s.push_str(&"─".repeat(wd + 2));
            s.push_str(if k + 1 == ncol { r } else { m });
        }
        Line::from(Span::styled(s, border))
    };
    out.push(rule("╭", "┬", "╮"));
    for (ri, r) in body.iter().enumerate() {
        let header = header_sep && ri == 0;
        let base = if header { Style::new().fg(theme::accent()).add_modifier(Modifier::BOLD) } else { fg(theme::text()) };
        let wrapped: Vec<Vec<Line<'static>>> = widths
            .iter()
            .enumerate()
            .map(|(k, wd)| {
                let c = r.get(k).map(String::as_str).unwrap_or("");
                wrap(inline(c, base), *wd, vec![], vec![])
            })
            .collect();
        let height = wrapped.iter().map(Vec::len).max().unwrap_or(1);
        for li in 0..height {
            let mut spans = vec![Span::styled("│", border)];
            for (k, wd) in widths.iter().enumerate() {
                let cell_line = wrapped[k].get(li).cloned().unwrap_or_default();
                let lw = super::text::line_width(&cell_line.spans);
                let gap = wd.saturating_sub(lw);
                let (lpad, rpad) = match aligns.get(k).copied().unwrap_or('l') {
                    'r' => (gap, 0),
                    'c' => (gap / 2, gap - gap / 2),
                    _ => (0, gap),
                };
                spans.push(Span::raw(" ".repeat(1 + lpad)));
                spans.extend(cell_line.spans);
                spans.push(Span::raw(" ".repeat(1 + rpad)));
                spans.push(Span::styled("│", border));
            }
            out.push(Line::from(spans));
        }
        if header {
            out.push(rule("├", "┼", "┤"));
        }
    }
    out.push(rule("╰", "┴", "╯"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect()
    }

    #[test]
    fn inline_styles() {
        let s = inline("a **b** *c* `d` ~~e~~ [f](http://x) snake_case_name", Style::new());
        let text: String = s.iter().map(|x| x.content.as_ref()).collect();
        assert_eq!(text, "a b c d e f (http://x) snake_case_name");
        assert!(s.iter().any(|x| x.content == "b" && x.style.add_modifier.contains(Modifier::BOLD)));
        assert!(s.iter().any(|x| x.content == "c" && x.style.add_modifier.contains(Modifier::ITALIC)));
        assert!(!s.iter().any(|x| x.content.contains("case") && x.style.add_modifier.contains(Modifier::ITALIC)));
        let lone = inline("2 * 3 = 6 and a*b", Style::new());
        let t: String = lone.iter().map(|x| x.content.as_ref()).collect();
        assert_eq!(t, "2 * 3 = 6 and a*b");
    }

    #[test]
    fn blocks_render() {
        let md = "# Title\n\nSome text.\n\n- one\n- two\n  - nested\n1. first\n> quote\n\n```rust\nfn main() {}\n```\n---\n- [x] done\n- [ ] todo";
        let lines = plain(&render(md, 40));
        assert!(lines.iter().any(|l| l == "Title"));
        assert!(lines.iter().any(|l| l.starts_with("• one")));
        assert!(lines.iter().any(|l| l.starts_with("  ◦ nested")));
        assert!(lines.iter().any(|l| l.starts_with("1. first")));
        assert!(lines.iter().any(|l| l.starts_with("▎ quote")));
        assert!(lines.iter().any(|l| l.contains("fn main() {}")));
        assert!(lines.iter().any(|l| l.starts_with("☑ done")));
        assert!(lines.iter().all(|l| width(l) <= 40), "{lines:#?}");
    }

    #[test]
    fn tables_render_aligned() {
        let md = "| name | qty |\n|:-----|----:|\n| apple | 3 |\n| kiwi | 12 |";
        let lines = plain(&render(md, 60));
        assert!(lines[0].starts_with('╭'));
        assert!(lines.iter().any(|l| l.contains("apple") && l.contains("  3 │")));
        let widths: Vec<usize> = lines.iter().map(|l| width(l)).collect();
        assert!(widths.windows(2).all(|p| p[0] == p[1]), "{lines:#?}");
        let narrow = plain(&render(md, 12));
        assert!(narrow.iter().any(|l| l.contains("apple")));
        let long = "| key | what |\n|---|---|\n| `a \\| b` | a fairly long description that has to wrap onto more lines |\n| `ctrl+j · \\` | short |";
        let lines = plain(&render(long, 40));
        let widths: Vec<usize> = lines.iter().map(|l| width(l)).collect();
        assert!(widths.iter().all(|x| *x == widths[0] && *x <= 40), "{lines:#?}");
        let all = lines.join(" ");
        assert!(all.contains("a | b") && all.contains("ctrl+j ·") && lines.iter().any(|l| l.contains('\\')) && all.contains("description") && all.contains("lines"), "{lines:#?}");
    }

    #[test]
    fn streaming_unterminated_fence() {
        let lines = plain(&render("text\n```py\nprint('hi')", 30));
        assert!(lines.iter().any(|l| l.contains("print('hi')")));
    }

    #[test]
    fn highlight_basics() {
        let mut st = HlState::default();
        let spans = highlight("let x = \"s\"; // note", "rust", &mut st);
        // With NO_COLOR every token looks the same, so they come as one span.
        let colored = std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
        assert!(spans.iter().any(|s| s.content == "let") || !colored);
        assert!(spans.iter().any(|s| s.content.contains("// note")));
        assert_eq!(spans.iter().map(|s| s.content.as_ref()).collect::<String>(), "let x = \"s\"; // note");
        let spans = highlight("/* open", "rust", &mut st);
        assert!(st.in_block_comment && spans.len() == 1);
        highlight("close */ x", "rust", &mut st);
        assert!(!st.in_block_comment);
    }

    #[test]
    fn underscores_in_a_name_are_part_of_it() {
        let text = |s: &str| inline(s, Style::new()).iter().map(|s| s.content.to_string()).collect::<String>();
        assert_eq!(text("call my__private__name and __this__"), "call my__private__name and this");
        assert_eq!(text("a_b_c and 2**3**4"), "a_b_c and 234");
    }
}
