//! Formatting and parsing for chat: the live progress message, approval and
//! question prompts, replies to them, commands, and message splitting.
//! Everything here is pure so it can be tested without a network.
use crate::config::Mode;
use crate::diff::DiffLine;
use crate::session::{Todo, TodoStatus};
use std::collections::HashMap;
use std::time::Duration;

/// Markdown hard line break: chat clients render a plain newline as a space.
const BR: &str = "  \n";
/// How many lines of steps the live card shows; older steps are tallied.
const MAX_LINES: usize = 14;
/// Indent for actions under the narration they belong to. An em space: chat
/// clients collapse ordinary leading spaces.
const INDENT: &str = "\u{2003}";
/// Longest the agent's words show, on the card and in the thread: long enough
/// that what it says it is doing is never cut in practice.
const SAID_MAX: usize = 3000;

#[derive(Clone, Debug, PartialEq)]
pub enum StepState {
    Running,
    Ok,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Tool { id: String, verb: String, detail: String, depth: u8, state: StepState, summary: String },
    /// What the agent said before its next actions: the heading of a step.
    Said(String),
    /// Something that happened, with its own emoji (a warning, a message read…).
    Note(String),
}

pub enum Phase {
    Working,
    Done { rounds: usize },
    Stopped,
    Failed,
    /// The user wrote during the turn, and a new card went below their message.
    Moved,
}

/// What shows that a turn is alive: how long since the agent last did
/// anything, and how long each running action has been going, by its id.
#[derive(Default)]
pub struct Live {
    pub quiet: Option<Duration>,
    pub running: HashMap<String, Duration>,
    pub waiting: bool,
}

/// A running action shows its time once it's this slow.
const SLOW: Duration = Duration::from_secs(10);

/// The progress card for a turn, edited in place while the agent works. While
/// it works: the task checklist and the latest steps, each step being what the
/// agent said followed by what it did. When done: a receipt (what it did, the
/// files it touched), since the answer follows right below.
pub fn activity(steps: &[Step], todos: &[Todo], elapsed: Duration, phase: &Phase) -> String {
    activity_live(steps, todos, elapsed, phase, &Live::default())
}

/// The card, with what shows that the turn is alive.
pub fn activity_live(steps: &[Step], todos: &[Todo], elapsed: Duration, phase: &Phase, live: &Live) -> String {
    let t = fmt_elapsed(elapsed);
    let header = match phase {
        Phase::Working if live.waiting => format!("⚡ **Working** · {t} · waiting for your answer"),
        Phase::Working => match live.quiet {
            Some(q) => format!("⚡ **Working** · {t} · last activity {}", ago(q)),
            None => format!("⚡ **Working** · {t}"),
        },
        Phase::Done { rounds } => format!("✅ **Done** · {t} · {}", plural(*rounds, "step")),
        Phase::Stopped => format!("⏹️ **Stopped** · {t}"),
        Phase::Failed => format!("⚠️ **Failed** · {t}"),
        Phase::Moved => format!("⤵️ **Continued below** · {t}"),
    };
    let mut blocks: Vec<String> = vec![];
    if let Phase::Done { .. } | Phase::Moved = phase {
        let mut lines = vec![header];
        let all = tally(steps.iter().filter(|s| !matches!(s, Step::Tool { verb, .. } if verb == "MCP")));
        if !all.is_empty() {
            lines.push(all);
        }
        lines.extend(mcp(steps));
        lines.extend(files(steps));
        blocks.push(lines.join(BR));
        // A card left behind keeps the agent's last words, so scrolling up
        // shows what it was doing; a finished turn's answer follows instead.
        if let Phase::Moved = phase
            && let Some(t) = steps.iter().rev().find_map(|s| if let Step::Said(t) = s { Some(t) } else { None })
        {
            blocks.push(said_line(t));
        }
        let list = checklist(todos);
        if !list.is_empty() {
            blocks.push(list.join(BR));
        }
        return blocks.join("\n\n");
    }
    let mut top = vec![header];
    top.extend(checklist(todos));
    blocks.push(top.join(BR));

    // The latest steps that fit; a step too long on its own keeps its tail.
    let gs = groups(steps);
    let mut shown: Vec<(Option<&str>, Vec<&Step>)> = vec![];
    let mut used = 0;
    for g in gs.iter().rev().filter(|g| !g.is_empty()) {
        let cost = g.items.len() + usize::from(g.said.is_some());
        if !shown.is_empty() && used + cost > MAX_LINES {
            break;
        }
        let keep = MAX_LINES.saturating_sub(usize::from(g.said.is_some())).max(1);
        let items: Vec<&Step> = g.items.iter().skip(g.items.len().saturating_sub(keep)).copied().collect();
        used += items.len() + usize::from(g.said.is_some());
        shown.push((g.said, items));
    }
    shown.reverse();
    let on_card = |s: &Step| shown.iter().any(|(_, items)| items.iter().any(|i| std::ptr::eq(*i, s)));
    let earlier = tally(steps.iter().filter(|s| !on_card(s)));
    if !earlier.is_empty() {
        blocks.push(format!("_{earlier} earlier_"));
    }
    for (said, items) in shown {
        blocks.push(step_lines(said, &items, &live.running).join(BR));
    }
    blocks.join("\n\n")
}

/// What the agent is doing, for `!status`.
pub fn now_doing(steps: &[Step], elapsed: Duration, live: &Live) -> String {
    let actions = steps.iter().filter(|s| matches!(s, Step::Tool { .. })).count();
    let mut parts = vec![format!("working for {}", fmt_elapsed(elapsed)), plural(actions, "action")];
    let running = steps.iter().rev().find_map(|s| match s {
        Step::Tool { id, verb, detail, state: StepState::Running, .. } => Some((verb, detail, live.running.get(id).copied().unwrap_or_default())),
        _ => None,
    });
    if live.waiting {
        parts.push("waiting for your answer".into());
    } else if let Some((verb, detail, t)) = running {
        let what = detail.lines().next().unwrap_or("").trim();
        let what = if what.is_empty() { escape(verb) } else { code(&clip(what, 60)) };
        parts.push(format!("now running {what} ({})", fmt_elapsed(t)));
    } else if let Some(q) = live.quiet {
        parts.push(format!("last activity {}", ago(q)));
    }
    parts.join(" · ")
}

/// What a long task has just finished on its list, and what's next.
pub fn milestone(before: &[Todo], after: &[Todo], elapsed: Duration) -> Option<String> {
    let was_done = |t: &Todo| before.iter().any(|b| b.content == t.content && matches!(b.status, TodoStatus::Done));
    let finished: Vec<&Todo> = after.iter().filter(|t| matches!(t.status, TodoStatus::Done) && !was_done(t)).collect();
    if finished.is_empty() {
        return None;
    }
    let done = after.iter().filter(|t| matches!(t.status, TodoStatus::Done)).count();
    let mut lines: Vec<String> = finished.iter().map(|t| format!("☑️ {}", escape(&clip(&t.content, 120)))).collect();
    let tail = format!("{done} of {} done · {}", after.len(), fmt_elapsed(elapsed));
    match after.iter().find(|t| matches!(t.status, TodoStatus::InProgress)) {
        Some(next) => lines.push(format!("🔸 Next: {} · {tail}", escape(&clip(&next.content, 120)))),
        None => lines.push(format!("_{tail}_")),
    }
    Some(lines.join(BR))
}

/// "just now", "12 s ago", "3 min ago".
fn ago(d: Duration) -> String {
    match d.as_secs() {
        s if s < 5 => "just now".into(),
        s if s < 60 => format!("{s} s ago"),
        s if s < 3600 => format!("{} min ago", s / 60),
        s => format!("{} h {} min ago", s / 3600, s % 3600 / 60),
    }
}

/// One message per finished step, for posting in a thread under the card:
/// everything the agent said and did, nothing collapsed. Returns the messages
/// for steps from `from` on, and where to continue next time. While the turn
/// runs (`all` false) the last step may still grow, so it waits.
pub fn step_messages(steps: &[Step], from: usize, all: bool) -> (Vec<String>, usize) {
    let gs = groups(steps);
    let upto = if all { gs.len() } else { gs.len().saturating_sub(1) };
    let msgs = gs.iter().take(upto).skip(from).filter(|g| !g.is_empty()).map(|g| step_lines(g.said, &g.items, &HashMap::new()).join(BR)).collect();
    (msgs, upto.max(from))
}

/// A step: what the agent said, then the actions it took.
struct Group<'a> {
    said: Option<&'a str>,
    items: Vec<&'a Step>,
}

impl Group<'_> {
    fn is_empty(&self) -> bool {
        self.said.is_none() && self.items.is_empty()
    }
}

/// Split steps at each thing the agent said. Plan updates are left out: the
/// checklist shows them. Indexes are stable as steps are added.
fn groups(steps: &[Step]) -> Vec<Group<'_>> {
    let mut gs = vec![Group { said: None, items: vec![] }];
    for s in steps {
        match s {
            Step::Said(t) => gs.push(Group { said: Some(t), items: vec![] }),
            Step::Tool { verb, .. } if verb == "Plan" => {}
            _ => gs.last_mut().expect("a group").items.push(s),
        }
    }
    gs
}

/// What the agent said, in full and with its line breaks.
fn said_line(t: &str) -> String {
    let lines: Vec<String> = clip(t.trim(), SAID_MAX).lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|l| !l.is_empty()).map(|l| escape(&l)).collect();
    format!("💬 {}", lines.join(BR))
}

fn step_lines(said: Option<&str>, items: &[&Step], running: &HashMap<String, Duration>) -> Vec<String> {
    let mut lines = vec![];
    if let Some(t) = said {
        lines.push(said_line(t));
    }
    let indent = if said.is_some() { INDENT } else { "" };
    for s in items {
        let l = match s {
            Step::Tool { id, verb, detail, depth, state, summary } => tool_line(verb, detail, *depth, state, summary, running.get(id).copied()),
            Step::Note(n) => escape(&clip(n.trim(), 160)),
            Step::Said(_) => continue,
        };
        lines.push(format!("{indent}{l}"));
    }
    lines
}

/// What kind of action a step is: its emoji, and how to count it.
struct Kind {
    emoji: &'static str,
    one: &'static str,
    many: &'static str,
}

fn kind(verb: &str, detail: &str) -> Kind {
    let k = |emoji, one, many| Kind { emoji, one, many };
    match verb {
        "Fetch" if search_query(detail).is_some() => k("🔎", "web search", "web searches"),
        "Fetch" => k("🌐", "page", "pages"),
        "Read" => k("📖", "read", "reads"),
        "Write" => k("📝", "file written", "files written"),
        "Edit" => k("✏️", "edit", "edits"),
        "Shell" => k("💻", "command", "commands"),
        "Check" => k("🧪", "check", "checks"),
        "Grep" => k("🔍", "code search", "code searches"),
        "List" | "Glob" | "Glob pattern" => k("📂", "listing", "listings"),
        "Outline" => k("🧭", "outline", "outlines"),
        "Memory" => k("🧠", "memory note", "memory notes"),
        "Skill" => k("🛠️", "skill", "skills"),
        "Recall" => k("🕰️", "recall", "recalls"),
        "Send" => k("📎", "file sent", "files sent"),
        "Delegate" => k("🤖", "sub-agent", "sub-agents"),
        "Plugin" => k("🧩", "plugin call", "plugin calls"),
        "Hook" => k("🪝", "hook step", "hook steps"),
        "MCP" => k("🔌", "MCP step", "MCP steps"),
        "Reminder" => k("⏰", "reminder", "reminders"),
        "Ask" => k("❓", "question", "questions"),
        "Plan" => k("📋", "plan update", "plan updates"),
        _ => k("🔧", "step", "steps"),
    }
}

/// One action, phone-sized: emoji, what it touched, the outcome. A running
/// action ends in ⏳, a failed one in ❌ and the reason.
fn tool_line(verb: &str, detail: &str, depth: u8, state: &StepState, summary: &str, running: Option<Duration>) -> String {
    let k = kind(verb, detail);
    let target = detail.lines().next().unwrap_or("").trim();
    let mut outcome = summary.lines().next().unwrap_or("").trim().to_string();
    let mut parts: Vec<String> = vec![];
    match verb {
        "Fetch" => {
            if let Some(q) = search_query(target) {
                parts.push(format!("“{}”", escape(&clip(&q, 80))));
                outcome.clear();
            } else {
                let (size, title) = match outcome.split_once(" · ") {
                    Some((size, title)) if *state == StepState::Ok => (size.to_string(), Some(title.to_string())),
                    _ => (outcome.clone(), None),
                };
                parts.push(escape(&host(target)));
                let words = title.unwrap_or_else(|| path_words(target));
                if !words.is_empty() {
                    parts.push(escape(&clip(&words, 70)));
                }
                outcome = if *state == StepState::Ok { size.trim_end_matches(" chars").to_string() } else { size };
            }
        }
        _ if target.is_empty() => parts.push(escape(verb)),
        "MCP" | "Hook" => parts.push(format!("**{verb}** {}", code(&clip(target, 70)))),
        _ => parts.push(code(&clip(target, 70))),
    }
    if verb == "Write" {
        outcome = outcome.replacen("created", "new", 1);
    }
    if *state == StepState::Ok && !outcome.is_empty() {
        parts.push(escape(&clip(&outcome, 80)));
    }
    let mut line = format!("{} {}", k.emoji, parts.join(" · "));
    match state {
        StepState::Running => match running.filter(|t| *t >= SLOW) {
            Some(t) => line.push_str(&format!(" ⏳ {}", fmt_elapsed(t))),
            None => line.push_str(" ⏳"),
        },
        StepState::Failed if outcome.is_empty() => line.push_str(" ❌"),
        StepState::Failed => line.push_str(&format!(" ❌ {}", escape(&clip(&outcome, 100)))),
        StepState::Ok => {}
    }
    if depth > 0 { format!("↳ {line}") } else { line }
}

/// `🌐 9 pages · 🔎 2 web searches`, in order of first use.
fn tally<'a>(steps: impl Iterator<Item = &'a Step>) -> String {
    let mut counts: Vec<(Kind, usize)> = vec![];
    for s in steps {
        let Step::Tool { verb, detail, state, .. } = s else { continue };
        // Others count when they fail too, but "1 file sent" would be a lie.
        if verb == "Plan" || (verb == "Send" && *state != StepState::Ok) {
            continue;
        }
        let k = kind(verb, detail);
        match counts.iter_mut().find(|(c, _)| c.emoji == k.emoji) {
            Some((_, n)) => *n += 1,
            None => counts.push((k, 1)),
        }
    }
    counts.iter().map(|(k, n)| format!("{} {n} {}", k.emoji, if *n == 1 { k.one } else { k.many })).collect::<Vec<_>>().join(" · ")
}

/// The MCP servers the turn used, and the tools it ran, for the receipt.
fn mcp(steps: &[Step]) -> Vec<String> {
    let mut used: Vec<(&str, Vec<(&str, usize)>)> = vec![];
    for s in steps {
        let Step::Tool { verb, detail, .. } = s else { continue };
        if verb != "MCP" {
            continue;
        }
        let (server, tool) = detail.split_once(" › ").unwrap_or((detail, ""));
        let at = used.iter().position(|(s, _)| *s == server).unwrap_or_else(|| {
            used.push((server, vec![]));
            used.len() - 1
        });
        if tool.is_empty() || tool.ends_with(" (looking it up)") {
            continue;
        }
        match used[at].1.iter_mut().find(|(t, _)| *t == tool) {
            Some((_, n)) => *n += 1,
            None => used[at].1.push((tool, 1)),
        }
    }
    let times = |(t, n): &(&str, usize)| if *n == 1 { code(t) } else { format!("{} ×{n}", code(t)) };
    used.iter().map(|(server, tools)| [vec![format!("🔌 **MCP** {}", code(server))], tools.iter().take(6).map(times).collect()].concat().join(" · ")).collect()
}

/// Files the turn created or changed, for the receipt.
fn files(steps: &[Step]) -> Vec<String> {
    struct F {
        path: String,
        created: Option<String>,
        adds: u64,
        dels: u64,
    }
    let mut fs: Vec<F> = vec![];
    for s in steps {
        let Step::Tool { verb, detail, state: StepState::Ok, summary, .. } = s else { continue };
        if verb != "Write" && verb != "Edit" {
            continue;
        }
        let path = detail.lines().next().unwrap_or("").trim().to_string();
        if path.is_empty() {
            continue;
        }
        let i = match fs.iter().position(|f| f.path == path) {
            Some(i) => i,
            None => {
                fs.push(F { path, created: None, adds: 0, dels: 0 });
                fs.len() - 1
            }
        };
        if let Some(rest) = summary.strip_prefix("created") {
            fs[i].created = Some(rest.trim_start_matches([' ', '·']).to_string());
        } else if let Some((a, d)) = summary.split_once(' ') {
            fs[i].adds += a.trim_start_matches('+').parse::<u64>().unwrap_or(0);
            fs[i].dels += d.trim_start_matches(['−', '-']).parse::<u64>().unwrap_or(0);
        }
    }
    let mut lines: Vec<String> = fs
        .iter()
        .take(8)
        .map(|f| match &f.created {
            Some(n) if n.is_empty() => format!("📝 {} · new", code(&f.path)),
            Some(n) => format!("📝 {} · new · {}", code(&f.path), escape(n)),
            None => format!("✏️ {} · +{} −{}", code(&f.path), f.adds, f.dels),
        })
        .collect();
    if fs.len() > 8 {
        lines.push(format!("_… {} more_", plural(fs.len() - 8, "file")));
    }
    lines
}

/// The task list as a checklist: ☑️ done, 🔸 in progress, ⬜ to do.
fn mark(status: TodoStatus) -> &'static str {
    match status {
        TodoStatus::Done => "☑️",
        TodoStatus::InProgress => "🔸",
        TodoStatus::Pending => "⬜",
    }
}

fn checklist(todos: &[Todo]) -> Vec<String> {
    let mut lines: Vec<String> = todos
        .iter()
        .take(8)
        .map(|t| {
            format!("{} {}", mark(t.status), escape(&clip(&t.content, 70)))
        })
        .collect();
    if todos.len() > 8 {
        lines.push(format!("_… {} more_", plural(todos.len() - 8, "task")));
    }
    lines
}

/// The query of a web-search URL (DuckDuckGo, Google, Bing, Brave, Startpage).
fn search_query(url: &str) -> Option<String> {
    let h = host(url);
    let engine = ["duckduckgo.", "google.", "bing.", "search.brave.", "startpage."].iter().any(|e| h.starts_with(e) || h.contains(&format!(".{e}")));
    if !engine {
        return None;
    }
    let query = url.split_once('?')?.1;
    let q = query.split('&').find_map(|kv| kv.strip_prefix("q=").or_else(|| kv.strip_prefix("query=")))?;
    let q = percent_decode(&q.replace('+', " "));
    let q = q.trim().to_string();
    (!q.is_empty()).then_some(q)
}

/// `https://www.example.com/a/b` → `example.com`.
fn host(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let h = rest.split(['/', '?', '#']).next().unwrap_or("");
    let h = h.rsplit('@').next().unwrap_or(h);
    h.strip_prefix("www.").unwrap_or(h).to_string()
}

/// A readable stand-in for a page title: the last part of the URL path.
fn path_words(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let path = rest.split(['?', '#']).next().unwrap_or("");
    let last = path.split('/').skip(1).filter(|p| !p.is_empty()).last().unwrap_or("");
    let last = last.rsplit_once('.').filter(|(_, ext)| ext.len() <= 5 && !ext.contains('-')).map(|(stem, _)| stem).unwrap_or(last);
    percent_decode(last).replace(['-', '_'], " ").trim().to_string()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What's to be approved, and how much of it is left out: what matters can be
/// at its end.
fn both_ends(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    match c.len() {
        0..=1500 => s.to_string(),
        n => format!("{}\n[… {} characters not shown …]\n{}", c[..1000].iter().collect::<String>(), n - 1500, c[n - 500..].iter().collect::<String>()),
    }
}

/// The chat message asking the user to approve an action.
pub fn approval(title: &str, body: &str, reason: &str, diff: &[DiffLine], always: Option<&str>, turn: Option<&str>) -> String {
    let mut s = format!("⚠️ **{}**", escape(title));
    if diff.is_empty() {
        s.push_str(&format!("\n\n```sh\n{}\n```\n\n", both_ends(body.trim()).replace("```", "ˋˋˋ")));
    } else {
        s.push_str(&format!(" {}\n\n```diff\n{}\n```\n\n", code(body.trim()), diff_text(diff, 40)));
    }
    if !reason.trim().is_empty() {
        s.push_str(&format!("▲ {}{BR}", escape(reason.trim())));
    }
    if title == crate::tools::ADMIN {
        s.push_str("Type **y** to allow once or **n** to decline.");
    } else {
        s.push_str("Reply **y** to allow or **n** to decline, or tell me what to do instead.");
    }
    if let Some(t) = turn {
        s.push_str(&format!("{BR}⏩ **s** = {}.", escape(t)));
    }
    if let Some(a) = always {
        s.push_str(&format!("{BR}♾️ **a** = {}.", escape(a)));
    }
    s
}

/// The chat message for an `ask_user` question.
pub fn question(q: &str, options: &[String]) -> String {
    let q = q.trim();
    // A longer one, like a plan, is Markdown, as the agent's answers are.
    let mut s = if q.contains('\n') { format!("❓ {q}\n\n") } else { format!("❓ **{}**\n\n", escape(q)) };
    for (i, o) in options.iter().enumerate() {
        s.push_str(&format!("{}. {}\n", i + 1, escape(o)));
    }
    s.push_str(if options.is_empty() { "\nReply with your answer." } else { "\nReply with a number or with your own answer." });
    s
}

/// A diff as unified-diff-ish text for a ```diff block, at most `max` lines.
pub fn diff_text(diff: &[DiffLine], max: usize) -> String {
    let mut out: Vec<String> = diff
        .iter()
        .take(max)
        .map(|l| match l {
            DiffLine::Ctx { text, .. } => format!(" {text}"),
            DiffLine::Del { text, .. } => format!("-{text}"),
            DiffLine::Add { text, .. } => format!("+{text}"),
            DiffLine::Gap(g) => format!("@@ {g} @@"),
        })
        .map(|l| l.replace("```", "ˋˋˋ"))
        .collect();
    if diff.len() > max {
        out.push(format!("@@ {} more @@", plural(diff.len() - max, "line")));
    }
    out.join("\n")
}

#[derive(Debug, PartialEq)]
pub enum Answer {
    Yes,
    Turn,
    Always,
    No,
    /// "No, do this instead."
    Instead(String),
}

/// Read a chat reply to an approval request.
pub fn parse_approval(text: &str, always_offered: bool, turn_offered: bool) -> Answer {
    let t = normalize(text);
    match t.as_str() {
        "y" | "yes" | "yep" | "yeah" | "ok" | "okay" | "sure" | "go" | "go ahead" | "do it" | "approve" | "approved" | "allow" | "run it" | "👍" | "✅" | "✔" => Answer::Yes,
        "a" | "always" | "always allow" | "yes always" => {
            if always_offered {
                Answer::Always
            } else {
                Answer::Yes
            }
        }
        "s" | "turn" | "whole turn" | "yes for the whole turn" | "yes to all" => if turn_offered { Answer::Turn } else { Answer::Yes },
        "n" | "no" | "nope" | "nah" | "deny" | "decline" | "don't" | "dont" | "❌" | "👎" | "✖" => Answer::No,
        _ => Answer::Instead(text.trim().to_string()),
    }
}

/// A reaction on an approval message: `Some(true)` approves, `Some(false)` declines.
pub fn reaction_answer(key: &str) -> Option<bool> {
    match normalize(key).as_str() {
        "✅" | "✔" | "👍" | "☑" => Some(true),
        "❌" | "✖" | "👎" | "🚫" => Some(false),
        _ => None,
    }
}

/// Read a chat reply to a question: an option number, an option's text, or free text.
pub fn parse_choice(text: &str, options: &[String]) -> String {
    let t = text.trim();
    if let Ok(n) = t.trim_end_matches('.').parse::<usize>()
        && (1..=options.len()).contains(&n)
    {
        return options[n - 1].clone();
    }
    options.iter().find(|o| o.trim().eq_ignore_ascii_case(t)).cloned().unwrap_or_else(|| t.to_string())
}

/// Chat commands, with a short description for `!help`.
pub const COMMANDS: &[(&str, &str)] = &[
    ("help", "this list"),
    ("stop", "interrupt what I'm doing"),
    ("retry", "try your last message again. You can add words: `!retry keep it short`"),
    ("cost", "what this session used, and what it cost"),
    ("status", "current task, mode, model, context tokens and when I compact"),
    ("new", "start a fresh session in this room"),
    ("mode", "show or switch the mode: auto, ask or plan"),
    ("permissions", "admin approvals and full access in your verified private chat: `!permissions full`, or `off`. `!yolo` turns it on right away"),
    ("model", "show or switch the model"),
    ("effort", "show or switch how hard the model thinks: minimal, low, medium, high, xhigh, max or off"),
    ("todo", "my task list, and how far I am"),
    ("jobs", "your reminders, daily research and host jobs: list, add, run now, pause, move to this room or cancel"),
    ("voice", "read answers aloud: `!voice on`, `off`, or `auto` (only those to voice notes)"),
    ("diff", "uncommitted changes in the workspace"),
    ("undo", "revert the file edits of my last turn"),
    ("compact", "summarize older turns to free up context"),
    ("project", "show or select a memory project in your verified private chat"),
    ("memory", "look up, correct or forget what I remember, in your verified private chat"),
    ("sessions", "recent sessions you can access in this workspace"),
    ("resume", "continue a session here (number or id from !sessions)"),
];

/// `!name args` or `/name args` for a known command (or alias).
pub fn parse_command(text: &str) -> Option<(String, String)> {
    let t = text.trim();
    let rest = t.strip_prefix('!').or_else(|| t.strip_prefix('/'))?;
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let name = name.to_ascii_lowercase();
    let args = if name == "yolo" && args.trim().is_empty() { "full yes" } else { args };
    let name = match name.as_str() {
        "cancel" | "abort" | "interrupt" => "stop",
        "reset" | "clear" => "new",
        "h" | "?" | "commands" => "help",
        "todos" | "tasks" => "todo",
        "reminders" | "reminder" => "jobs",
        "permission" | "yolo" => "permissions",
        n => n,
    };
    COMMANDS.iter().any(|(n, _)| *n == name).then(|| (name.to_string(), args.trim().to_string()))
}

/// How `!help` groups them.
const GROUPS: &[(&str, &[&str])] = &[
    ("🏃 The task", &["stop", "retry", "undo", "todo", "diff"]),
    ("💬 The conversation", &["new", "sessions", "resume", "compact"]),
    ("📊 How it's going", &["status", "cost"]),
    ("⚙️ How I work", &["mode", "model", "effort", "permissions", "voice"]),
    ("🧠 What I keep", &["memory", "project", "jobs"]),
];

pub fn help(custom: &[crate::commands::Command]) -> String {
    let mut s = String::from("👋 **Commands**\n");
    for (title, names) in GROUPS {
        s.push_str(&format!("\n**{title}**\n\n"));
        for (n, d) in names.iter().filter_map(|n| COMMANDS.iter().find(|(c, _)| c == n)) {
            s.push_str(&format!("- `!{n}`: {d}\n"));
        }
    }
    let mut own = custom.iter().filter(|c| !COMMANDS.iter().any(|(n, _)| *n == c.name)).peekable();
    if own.peek().is_some() {
        s.push_str("\n**✨ Your own**\n\n");
    }
    for c in own {
        s.push_str(&format!("- `!{}`: {}\n", c.name, escape(&c.description)));
    }
    s.push_str("\nAnything else is a message for me. While I'm working, new messages reach me at my next step.");
    s
}

/// Lines that each stay on their own. An empty one starts a new block.
pub fn lines(all: &[String]) -> String {
    all.split(String::is_empty).filter(|block| !block.is_empty()).map(|block| block.join(BR)).collect::<Vec<_>>().join("\n\n")
}

/// ▰▰▰▱▱▱▱▱▱▱ for 3 of 10.
pub fn bar(part: u64, of: u64) -> String {
    let full = (part.saturating_mul(100)).checked_div(of).unwrap_or(0).min(100).div_ceil(10) as usize;
    format!("{}{}", "▰".repeat(full), "▱".repeat(10 - full))
}

/// `Mode::describe_for` has it in full, for `!mode`.
pub fn mode_in_short(mode: Mode, checked: bool) -> &'static str {
    match mode {
        Mode::Auto if checked => "I work by myself, with a safety check",
        Mode::Auto => "I ask before risky steps",
        Mode::Ask => "I ask before every change",
        Mode::Plan => "I only read, and then show a plan",
    }
}

/// `!todo`: all of the list, with the marks of the progress card.
pub fn todo(todos: &[Todo]) -> String {
    let done = todos.iter().filter(|t| t.status == TodoStatus::Done).count();
    let mut all = vec![format!("📋 **Tasks** · {done} of {} done", todos.len()), String::new()];
    all.extend(todos.iter().map(|t| format!("{} {}", mark(t.status), escape(&t.content))));
    lines(&all)
}

/// `!model`: the one in use, and on ezllm the combos to choose from.
/// `listed`: what ezllm has for this key, or nothing.
pub fn model(name: &str, new: bool, busy: bool, listed: &[String]) -> String {
    let mut all = vec![format!("🧠 Model: {}{}", code(name), if new && busy { ", from the next task on" } else { "" })];
    if new {
        all.push("This chat uses it until I restart. To keep it, set `EZHARNESS_MODEL`.".into());
        if !listed.is_empty() && !listed.iter().any(|m| m == name) {
            all.extend([String::new(), "⚠️ ezllm didn't list that name when I started. If it isn't a new one, check the spelling.".into()]);
        }
        return lines(&all);
    }
    // The name of a combo never has a slash; a provider's model always does.
    let mut combos: Vec<_> = listed.iter().filter(|m| !m.contains('/') && *m != name).collect();
    combos.sort();
    if !combos.is_empty() {
        let more = if combos.len() > 12 { format!(" and {} more", combos.len() - 12) } else { String::new() };
        all.extend([String::new(), format!("Also on ezllm: {}{more}", combos.iter().take(12).map(|m| code(m)).collect::<Vec<_>>().join(", "))]);
    }
    all.extend([String::new(), "Switch with `!model NAME`.".into()]);
    lines(&all)
}

pub fn context(limits: crate::llm::Limits, used: Option<u64>) -> String {
    let total = limits.context as u64;
    let window = match used {
        Some(n) => format!("{} **{}%** · ~{} of {} tokens", bar(n, total), n.saturating_mul(100) / total, grouped(n), grouped(total)),
        None => format!("{} tokens", grouped(total)),
    };
    format!("📏 Context: {window} · compacts near {} tokens", grouped(limits.compact_tokens as u64))
}

/// `1234567` as `1,234,567`.
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

/// `!cost`: what the session used, for a small screen. `/cost` in the terminal
/// has every count.
pub fn cost(meta: &crate::session::Meta, tools: &std::collections::BTreeMap<&str, usize>, ezllm: Option<(std::sync::Arc<crate::llm::ezllm::Ezllm>, crate::llm::ezllm::Spent)>) -> String {
    use crate::llm::{ezllm::money, Usage};
    if meta.tokens_in + meta.tokens_out == 0 {
        return "💰 Nothing used in this session yet.".into();
    }
    let mut total = Usage::default();
    let mut parts = vec![];
    for (model, used) in &meta.usage_by_model {
        total.accumulate(used.combined());
        for (what, u) in [("", used.chat), (" · 🗜️ summaries", used.compaction), (" · 👥 helpers", used.delegated)] {
            if u.attempts > 0 {
                parts.push(format!("🤖 {}{what}: {} in · {} out", code(model), grouped(u.input), grouped(u.output)));
            }
        }
    }
    let mut all = vec!["💰 **What this session used**".to_string(), String::new()];
    if let Some((_, spent)) = &ezllm {
        // Requests from before ezllm knew the conversation aren't in its count.
        let of = if spent.calls < total.attempts { format!("{} of {} requests", spent.calls, total.attempts) } else { plural(spent.calls as usize, "request") };
        all.push(match spent.usd {
            Some(usd) => format!("💵 **{}** for {of}", money(usd)),
            None => format!("💵 No price set in ezllm for these models ({of})"),
        });
    } else if total.attempts > 0 {
        all.push(format!("📨 {}", plural(total.attempts as usize, "request")));
    }
    all.push(format!("📥 {} tokens in", grouped(meta.tokens_in)));
    all.push(format!("📤 {} tokens out{}", grouped(meta.tokens_out), total.reasoning.filter(|&n| n > 0).map(|n| format!(" (🧠 {} of them thinking)", grouped(n))).unwrap_or_default()));
    if let Some(share) = total.cache_read.and_then(|read| (read * 100).checked_div(total.input)) {
        all.push(format!("♻️ {} **{share}%** of the input came from the cache", bar(share, 100)));
    }
    if total.reported < total.attempts {
        all.push(format!("⚠️ {} didn't say how many tokens they used", plural((total.attempts - total.reported) as usize, "request")));
    }
    if parts.len() > 1 {
        all.extend([String::new(), "**By model**".into(), String::new()]);
        all.extend(parts);
    }
    if !tools.is_empty() {
        let mut tools: Vec<_> = tools.iter().collect();
        tools.sort_by_key(|(_, bytes)| std::cmp::Reverse(**bytes));
        all.extend([String::new(), "**Tool output it still remembers**".into(), String::new()]);
        all.extend(tools.iter().take(5).map(|(name, bytes)| format!("🔧 {} · {}", code(name), super::human_size(**bytes as u64))));
        if tools.len() > 5 {
            all.push(format!("… and {}", plural(tools.len() - 5, "more tool")));
        }
    }
    if let Some((ez, _)) = &ezllm {
        all.extend([String::new(), format!("🔀 ezllm {} · 🔑 {}", escape(&ez.version), code(&ez.client))]);
    }
    lines(&all)
}

/// Split Markdown into chunks of at most `max` characters, preferring
/// paragraph breaks and closing/reopening code fences across chunks.
pub fn split_markdown(text: &str, max: usize) -> Vec<String> {
    let max = max.max(200);
    if text.chars().count() <= max {
        return vec![text.to_string()];
    }
    let mut chunks = Vec::new();
    let mut cur = String::new();
    let mut fence: Option<String> = None;
    let flush = |cur: &mut String, fence: &Option<String>, chunks: &mut Vec<String>| {
        if cur.trim().is_empty() {
            cur.clear();
            return;
        }
        if fence.is_some() {
            if !cur.ends_with('\n') {
                cur.push('\n');
            }
            cur.push_str("```");
        }
        chunks.push(std::mem::take(cur).trim_end().to_string());
        if let Some(f) = fence {
            cur.push_str(f);
            cur.push('\n');
        }
    };
    for line in text.split_inclusive('\n') {
        let mut line = line.to_string();
        // A single line too long for any chunk: hard-split it.
        while line.chars().count() > max - 10 {
            let cut = line.char_indices().nth(max - 20).map(|(i, _)| i).unwrap_or(line.len());
            let head: String = line[..cut].to_string();
            line = line[cut..].to_string();
            if cur.chars().count() + head.chars().count() + 4 > max {
                flush(&mut cur, &fence, &mut chunks);
            }
            cur.push_str(&head);
            cur.push('\n');
        }
        if cur.chars().count() + line.chars().count() + 4 > max {
            flush(&mut cur, &fence, &mut chunks);
        }
        let is_fence = line.trim_start().starts_with("```");
        cur.push_str(&line);
        if is_fence {
            fence = if fence.is_some() { None } else { Some(line.trim().to_string()) };
        }
        // Prefer to end a chunk at a paragraph break once it's reasonably full.
        if fence.is_none() && line.trim().is_empty() && cur.chars().count() > max * 6 / 10 {
            flush(&mut cur, &fence, &mut chunks);
        }
    }
    if !cur.trim().is_empty() {
        chunks.push(cur.trim_end().to_string());
    }
    chunks
}

/// Lowercase, without surrounding whitespace, trailing punctuation or emoji variation selectors.
fn normalize(s: &str) -> String {
    s.trim().trim_end_matches(['.', '!', ',']).replace('\u{fe0f}', "").trim().to_lowercase()
}

pub fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Escape characters that Markdown would treat as formatting.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '*' | '_' | '`' | '[' | ']' | '<' | '>' | '#' | '|' | '~') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Inline code that survives backticks in the content.
pub fn code(s: &str) -> String {
    format!("`{}`", s.replace('`', "ˋ"))
}

/// With a capital and a full stop, for messages that other places show in their own way.
pub fn sentence(s: &str) -> String {
    let mut c = s.chars();
    let first = c.next().map(|f| f.to_uppercase().collect::<String>()).unwrap_or_default();
    format!("{first}{}{}", c.as_str(), if s.ends_with(['.', '!', '?']) { "" } else { "." })
}

pub fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

pub fn fmt_elapsed(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_has_every_command_once() {
        let dir = std::env::temp_dir().join(format!("ezh-help-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["standup", "stop"] {
            std::fs::write(dir.join(format!("{name}.md")), "mine").unwrap();
        }
        let s = help(&crate::commands::scan(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
        println!("{s}");
        for (n, _) in COMMANDS.iter().filter(|(n, _)| *n != "help") {
            assert_eq!(s.matches(&format!("- `!{n}`: ")).count(), 1, "{n}\n{s}");
        }
        assert!(s.contains("**✨ Your own**\n\n- `!standup`: mine") && !help(&[]).contains("Your own"));
    }

    #[test]
    fn short_replies_keep_their_lines_apart() {
        let todo = |content: &str, status| Todo { content: content.into(), status };
        assert_eq!(super::todo(&[todo("Build", TodoStatus::Done), todo("Run", TodoStatus::InProgress), todo("Tell", TodoStatus::Pending)]), "📋 **Tasks** · 1 of 3 done\n\n☑️ Build  \n🔸 Run  \n⬜ Tell");
        assert_eq!((bar(0, 100).as_str(), bar(1, 100).as_str(), bar(300, 100).as_str(), bar(1, 0).as_str()), ("▱▱▱▱▱▱▱▱▱▱", "▰▱▱▱▱▱▱▱▱▱", "▰▰▰▰▰▰▰▰▰▰", "▱▱▱▱▱▱▱▱▱▱"));
        let listed: Vec<String> = ["main", "coder", "acme/glm"].map(String::from).into();
        assert_eq!(model("main", false, false, &listed), "🧠 Model: `main`\n\nAlso on ezllm: `coder`\n\nSwitch with `!model NAME`.");
        assert!(!model("coder", true, false, &listed).contains("⚠️") && !model("any", true, false, &[]).contains("⚠️"));
        assert!(model("codr", true, true, &listed).contains("check the spelling"));
    }

    #[test]
    fn cost_is_easy_to_read() {
        use crate::llm::{ezllm::{Ezllm, Spent}, RunUsage, Usage};
        let mut meta = crate::session::Meta::new("vscode");
        assert_eq!(cost(&meta, &Default::default(), None), "💰 Nothing used in this session yet.");
        let chat = Usage { attempts: 13, reported: 13, input: 203_330, output: 2_043, cache_read: Some(159_280), reasoning: Some(709), ..Usage::default() };
        let mut used = RunUsage::default();
        used.chat = chat;
        meta.add_usage("vscode", &used);
        let tools = [("plugin", 673), ("read_file", 4386), ("shell", 20_284)].into();
        let ez = std::sync::Arc::new(Ezllm { version: "2.7.0".into(), client: "ezcode".into(), ..Ezllm::default() });
        let s = cost(&meta, &tools, Some((ez.clone(), Spent { calls: 6, usd: Some(0.0038) })));
        println!("{s}");
        for line in ["💵 **$0.0038** for 6 of 13 requests", "📥 203,330 tokens in", "📤 2,043 tokens out (🧠 709 of them thinking)", "♻️ ▰▰▰▰▰▰▰▰▱▱ **78%** of the input came from the cache", "🔀 ezllm 2.7.0 · 🔑 `ezcode`"] {
            assert!(s.lines().any(|l| l.trim_end() == line), "{line}\n{s}");
        }
        assert!(s.find("`shell`") < s.find("`read_file`") && !s.contains("By model") && !s.contains("unknown") && !s.contains("⚠️"), "{s}");

        // Another model, summaries, a request that didn't report, and no ezllm.
        let some = |attempts, reported| Usage { attempts, reported, input: 1_000, output: 10, ..Usage::default() };
        let mut used = RunUsage::default();
        (used.chat, used.compaction) = (some(2, 1), some(1, 1));
        meta.add_usage("other", &used);
        let s = cost(&meta, &Default::default(), None);
        println!("{s}");
        assert!(s.contains("📨 16 requests") && s.contains("🤖 `other`: 1,000 in · 10 out") && s.contains("🤖 `other` · 🗜️ summaries: 1,000 in"), "{s}");
        assert!(s.contains("⚠️ 1 request didn't say") && !s.contains("💵") && !s.contains("🔧"), "{s}");
        let s = cost(&meta, &Default::default(), Some((ez, Spent { calls: 16, usd: None })));
        assert!(s.contains("💵 No price set in ezllm for these models (16 requests)"), "{s}");
        assert_eq!((grouped(0), grouped(999), grouped(1_234_567)), ("0".into(), "999".into(), "1,234,567".into()));
    }

    #[test]
    fn chat_shows_when_mcp_is_used() {
        let step = |detail: &str, state| Step::Tool { id: "1".into(), verb: "MCP".into(), detail: detail.into(), depth: 0, state, summary: "done".into() };
        let steps = [
            step("time", StepState::Ok),
            step("time › convert (looking it up)", StepState::Ok),
            step("time › convert", StepState::Ok),
            step("time › convert", StepState::Ok),
            step("time › now", StepState::Running),
        ];
        let t = Duration::from_secs(1);
        let card = activity(&steps, &[], t, &Phase::Working);
        assert!(card.contains("🔌 **MCP** `time › convert` · done") && card.contains("🔌 **MCP** `time › now` ⏳"), "{card}");
        let done = activity(&steps, &[], t, &Phase::Done { rounds: 1 });
        assert!(done.contains("🔌 **MCP** `time` · `convert` ×2 · `now`"), "{done}");
    }


    #[test]
    fn the_card_shows_that_it_is_alive() {
        let steps = vec![Step::Said("Probing.".into()), t("Shell", "make firmware", StepState::Running, ""), t("Shell", "ls", StepState::Running, "")];
        let secs = Duration::from_secs;
        let live = Live { quiet: Some(secs(12)), running: [("Shellmake firmware".to_string(), secs(250)), ("Shellls".to_string(), secs(3))].into(), waiting: false };
        let a = activity_live(&steps, &[], secs(1710), &Phase::Working, &live);
        assert!(a.starts_with("⚡ **Working** · 28:30 · last activity 12 s ago"), "{a}");
        assert!(a.contains("💻 `make firmware` ⏳ 4:10") && a.ends_with("💻 `ls` ⏳"), "only slow ones show their time: {a}");
        assert!(activity_live(&steps, &[], secs(5), &Phase::Working, &Live { waiting: true, ..Live::default() }).starts_with("⚡ **Working** · 0:05 · waiting for your answer"));
        assert!(activity(&steps, &[], secs(5), &Phase::Working).starts_with("⚡ **Working** · 0:05\n"), "without a clock, as before");
        let moved = activity(&steps, &[], secs(90), &Phase::Moved);
        assert!(moved.starts_with("⤵️ **Continued below** · 1:30") && moved.contains("2 commands") && !moved.contains("⏳"), "a receipt: {moved}");

        assert_eq!(now_doing(&steps, secs(1710), &live), "working for 28:30 · 2 actions · now running `ls` (0:03)");
        let done = [t("Shell", "make", StepState::Ok, "")];
        assert_eq!(now_doing(&done, secs(61), &Live { quiet: Some(secs(200)), ..Live::default() }), "working for 1:01 · 1 action · last activity 3 min ago");
        assert_eq!(now_doing(&done, secs(61), &Live { waiting: true, ..Live::default() }), "working for 1:01 · 1 action · waiting for your answer");
        assert_eq!([ago(secs(2)), ago(secs(59)), ago(secs(3600 + 120))], ["just now", "59 s ago", "1 h 2 min ago"]);
    }

    fn t(verb: &str, detail: &str, state: StepState, summary: &str) -> Step {
        Step::Tool { id: format!("{verb}{detail}"), verb: verb.into(), detail: detail.into(), depth: 0, state, summary: summary.into() }
    }

    #[test]
    fn only_files_that_arrived_count_as_sent() {
        let done = |steps: &[Step]| activity(steps, &[], Duration::from_secs(1), &Phase::Done { rounds: 1 });
        let (ok, failed) = (t("Send", "a.pdf", StepState::Ok, "3 KB"), t("Send", "b.pdf", StepState::Failed, "b.pdf was not sent"));
        assert!(done(&[ok, failed.clone()]).contains("📎 1 file sent"));
        assert!(!done(std::slice::from_ref(&failed)).contains("sent"));
        assert!(activity(&[failed], &[], Duration::from_secs(1), &Phase::Working).contains("📎 `b.pdf` ❌ b.pdf was not sent"));
    }

    /// The research run from the first day of real use.
    fn amd_run() -> (Vec<Step>, Vec<Todo>) {
        let steps = vec![
            t("Fetch", "https://www.amd.com/en/products/processors/ryzen-ai-max.html", StepState::Ok, "20k chars · AMD Ryzen™ AI Max+ PRO 495"),
            Step::Said("AMD's own page for the flagship Max+ PRO 495 checks out.\nNow verifying pricing and the first shipped systems.".into()),
            t("Fetch", "https://videocardz.com/newz/first-amd-gorgon-halo-pc-with-max-pro-495-launches", StepState::Ok, "20k chars · First AMD Gorgon Halo PC launches"),
            t("Fetch", "https://hothardware.com/news/amd-shows-off-gorgon-point-ryzen-ai-max-400-series", StepState::Ok, "6k chars"),
            t("Fetch", "https://duckduckgo.com/html/?q=%22Ryzen+AI+Max+PRO+490%22+specs", StepState::Ok, "383 chars · DuckDuckGo"),
            Step::Said("Verified across AMD and Tom's Hardware. Saving a summary to `notes/` for you.".into()),
            t("Plan", "3 tasks", StepState::Ok, "2/3 done"),
            t("List", "notes", StepState::Ok, "0 entries"),
            t("Write", "notes/amd-gorgon-halo.md", StepState::Ok, "created · 80 lines"),
            t("Edit", "notes/amd-gorgon-halo.md", StepState::Ok, "+3 −1"),
            t("Shell", "wc -l notes/*.md", StepState::Running, ""),
        ];
        let todos = vec![
            Todo { content: "Find the specs".into(), status: TodoStatus::Done },
            Todo { content: "Verify pricing".into(), status: TodoStatus::Done },
            Todo { content: "Save a summary".into(), status: TodoStatus::InProgress },
        ];
        (steps, todos)
    }

    #[test]
    fn the_card_groups_steps_under_what_the_agent_said() {
        let (steps, todos) = amd_run();
        let a = activity(&steps, &todos, Duration::from_secs(41), &Phase::Working);
        assert!(a.starts_with("⚡ **Working** · 0:41"), "{a}");
        assert!(a.contains("☑️ Find the specs  \n☑️ Verify pricing  \n🔸 Save a summary"), "{a}");
        assert!(a.contains("💬 AMD's own page for the flagship Max+ PRO 495 checks out.  \nNow verifying"), "narration keeps its line breaks: {a}");
        assert!(a.contains("\u{2003}🌐 videocardz.com · First AMD Gorgon Halo PC launches · 20k"), "site and title, not the URL: {a}");
        assert!(a.contains("\u{2003}🌐 hothardware.com · amd shows off gorgon point ryzen ai max 400 series · 6k"), "no title: words from the path: {a}");
        assert!(a.contains("\u{2003}🔎 “\"Ryzen AI Max PRO 490\" specs”"), "searches show the query: {a}");
        assert!(a.contains("💬 Verified across AMD and Tom's Hardware. Saving a summary to \\`notes/\\` for you."), "{a}");
        assert!(a.contains("\u{2003}📝 `notes/amd-gorgon-halo.md` · new · 80 lines"), "{a}");
        assert!(a.contains("\u{2003}✏️ `notes/amd-gorgon-halo.md` · +3 −1"), "{a}");
        assert!(a.ends_with("\u{2003}💻 `wc -l notes/*.md` ⏳"), "running steps end in ⏳: {a}");
        assert!(!a.contains("Plan") && !a.contains("📋"), "plan updates are in the checklist: {a}");
        assert!(a.contains("\n\n🌐 amd.com · AMD Ryzen™ AI Max+ PRO 495 · 20k\n\n💬"), "steps before any narration stand alone, unindented: {a}");
    }

    #[test]
    fn older_steps_are_tallied_and_failures_explained() {
        let mut steps = vec![];
        for i in 0..20 {
            steps.push(Step::Said(format!("step {i}")));
            steps.push(t("Fetch", &format!("https://example.com/p{i}"), StepState::Ok, "1k chars · Page"));
        }
        steps.push(t("Shell", "cargo test", StepState::Failed, "exit 101 · 3.2s"));
        let a = activity(&steps, &[], Duration::from_secs(90), &Phase::Failed);
        assert!(a.starts_with("⚠️ **Failed** · 1:30"), "{a}");
        assert!(a.contains("_🌐 14 pages earlier_"), "{a}");
        assert!(a.ends_with("\u{2003}💻 `cargo test` ❌ exit 101 · 3.2s"), "{a}");
        let lines = a.lines().filter(|l| l.starts_with('\u{2003}') || l.starts_with("💬")).count();
        assert!(lines <= MAX_LINES, "{lines} lines: {a}");
        // One huge step keeps its tail.
        let big: Vec<Step> = (0..30).map(|i| t("Read", &format!("f{i}.rs"), StepState::Ok, "10 lines")).collect();
        let b = activity(&big, &[], Duration::from_secs(5), &Phase::Working);
        assert!(b.contains("_📖 16 reads earlier_") && b.contains("`f29.rs`") && !b.contains("`f13.rs`"), "{b}");
    }

    #[test]
    fn the_agents_words_are_never_cut() {
        let long = format!("{}\n\n  Then   the tests.  ", "I am reading the build scripts. ".repeat(20));
        let mut steps = vec![Step::Said(long)];
        steps.extend((0..30).map(|i| t("Shell", &format!("make {i}"), StepState::Ok, "")));
        let a = activity(&steps, &[], Duration::from_secs(60), &Phase::Working);
        assert!(a.contains(&format!("💬 {}  \nThen the tests.  \n\u{2003}💻", "I am reading the build scripts. ".repeat(20).trim())), "all of it, with its breaks: {a}");
        assert!(a.contains("`make 29`") && !a.contains("`make 16`"), "commands make room: {a}");
        // A card left behind keeps the last words, and only those.
        steps.insert(0, Step::Said("First words.".into()));
        let moved = activity(&steps, &[], Duration::from_secs(60), &Phase::Moved);
        assert!(moved.starts_with("⤵️ **Continued below**") && moved.contains("\n\n💬 I am reading"), "{moved}");
        assert!(moved.ends_with("Then the tests."), "{moved}");
        assert!(!moved.contains("First words."), "{moved}");
        let done = activity(&steps, &[], Duration::from_secs(60), &Phase::Done { rounds: 1 });
        assert!(!done.contains("💬"), "the answer follows a finished card: {done}");
        // Past the cap it is cut, so one message can't fill the card.
        let huge = activity(&[Step::Said("x".repeat(SAID_MAX + 50))], &[], Duration::from_secs(1), &Phase::Working);
        assert!(huge.contains(&format!("{}…", "x".repeat(SAID_MAX - 1))) && !huge.contains(&"x".repeat(SAID_MAX)), "capped");
    }

    #[test]
    fn the_done_card_is_a_receipt() {
        let (steps, todos) = amd_run();
        let done: Vec<Todo> = todos.into_iter().map(|t| Todo { status: TodoStatus::Done, ..t }).collect();
        let a = activity(&steps, &done, Duration::from_secs(53), &Phase::Done { rounds: 12 });
        assert_eq!(
            a,
            "✅ **Done** · 0:53 · 12 steps  \n🌐 3 pages · 🔎 1 web search · 📂 1 listing · 📝 1 file written · ✏️ 1 edit · 💻 1 command  \n📝 `notes/amd-gorgon-halo.md` · new · 80 lines\n\n☑️ Find the specs  \n☑️ Verify pricing  \n☑️ Save a summary"
        );
        let edited = activity(&[t("Edit", "a.rs", StepState::Ok, "+2 −1"), t("Edit", "a.rs", StepState::Ok, "+1 −0")], &[], Duration::from_secs(3725), &Phase::Done { rounds: 1 });
        assert_eq!(edited, "✅ **Done** · 1:02:05 · 1 step  \n✏️ 2 edits  \n✏️ `a.rs` · +3 −1");
    }

    #[test]
    fn steps_go_to_the_thread_once_finished() {
        let (steps, _) = amd_run();
        let (msgs, next) = step_messages(&steps, 0, false);
        assert_eq!(next, 2, "the last step may still grow");
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0], "🌐 amd.com · AMD Ryzen™ AI Max+ PRO 495 · 20k");
        assert!(msgs[1].starts_with("💬 AMD's own page") && msgs[1].contains("\u{2003}🔎"), "{}", msgs[1]);
        let (rest, next) = step_messages(&steps, next, true);
        assert_eq!((rest.len(), next), (1, 3));
        assert!(rest[0].contains("📝 `notes/amd-gorgon-halo.md`"));
        assert_eq!(step_messages(&steps, 3, true).0.len(), 0, "nothing posted twice");
    }

    #[test]
    fn urls_become_readable() {
        assert_eq!(search_query("https://www.google.com/search?hl=en&q=rust+%26+matrix"), Some("rust & matrix".into()));
        assert_eq!(search_query("https://example.com/?q=x"), None);
        assert_eq!(host("https://user@www.example.org:8443/a"), "example.org:8443");
        assert_eq!(path_words("https://x.dev/blog/my_first-post.html?x=1"), "my first post");
        assert_eq!(path_words("https://x.dev/"), "");
    }

    #[test]
    fn approval_and_question_prompts() {
        let a = approval("Run this risky command?", "rm -rf build", "recursive delete", &[], Some("always allow `rm` this session"), Some("all `rm`"));
        assert!(a.contains("**y**") && a.contains("**s** = all") && a.find("**s**") < a.find("**a**"), "{a}");
        assert!(a.contains("```sh\nrm -rf build\n```"));
        assert!(a.contains("▲ recursive delete"));
        assert!(a.ends_with("**a** = always allow \\`rm\\` this session."));
        let d = vec![DiffLine::Gap("⋮ 3 unchanged lines".into()), DiffLine::Del { old: 4, text: "a".into() }, DiffLine::Add { new: 4, text: "b".into() }];
        let e = approval("Apply this edit?", "src/x.rs", "ask mode", &d, None, None);
        assert!(!e.contains("**s**"), "{e}");
        assert!(e.contains("**Apply this edit?** `src/x.rs`\n\n```diff\n@@ ⋮ 3 unchanged lines @@\n-a\n+b\n```"), "{e}");
        let q = question("Which one?", &["first".into(), "second".into()]);
        assert!(q.contains("1. first\n2. second\n"));
        let plan = question("Here's the plan:\n\n| File | Change |\n|---|---|\n| a.rs | x |\n\nHow should I go on?", &["Start in auto mode".into()]);
        assert!(plan.starts_with("❓ Here's the plan:\n\n| File | Change |") && plan.contains("1. Start in auto mode"), "{plan}");
    }

    #[test]
    fn reads_replies() {
        assert_eq!(parse_approval(" Yes! ", false, false), Answer::Yes);
        assert_eq!(parse_approval("y", true, true), Answer::Yes);
        assert_eq!((parse_approval("S", false, true), parse_approval("s", true, false)), (Answer::Turn, Answer::Yes));
        assert_eq!(parse_approval("a", true, false), Answer::Always);
        assert_eq!(parse_approval("always", false, false), Answer::Yes, "no always grant offered: plain yes");
        assert_eq!(parse_approval("No.", true, false), Answer::No);
        assert_eq!(parse_approval("👍\u{fe0f}", true, false), Answer::Yes);
        assert_eq!(parse_approval("use trash instead", true, false), Answer::Instead("use trash instead".into()));
        assert_eq!(reaction_answer("✔\u{fe0f}"), Some(true));
        assert_eq!(reaction_answer("❌"), Some(false));
        assert_eq!(reaction_answer("🎉"), None);
        let opts = vec!["Rust".to_string(), "Go".to_string()];
        assert_eq!(parse_choice("2", &opts), "Go");
        assert_eq!(parse_choice("rust", &opts), "Rust");
        assert_eq!(parse_choice("3", &opts), "3");
        assert_eq!(parse_choice("neither, use C", &opts), "neither, use C");
    }

    #[test]
    fn parses_commands_but_not_paths() {
        assert_eq!(parse_command("!stop"), Some(("stop".into(), String::new())));
        assert_eq!(parse_command("/mode  plan "), Some(("mode".into(), "plan".into())));
        assert_eq!(parse_command("!permission full yes"), Some(("permissions".into(), "full yes".into())));
        assert_eq!(parse_command("!yolo"), Some(("permissions".into(), "full yes".into())));
        assert_eq!(parse_command("!yolo off"), Some(("permissions".into(), "off".into())));
        assert_eq!(parse_command("!Cancel"), Some(("stop".into(), String::new())));
        assert_eq!(parse_command("/etc/hosts is broken"), None);
        assert_eq!(parse_command("!important: fix it"), None);
        assert_eq!(parse_command("stop"), None, "plain words are messages");
    }

    #[test]
    fn splits_long_markdown_safely() {
        let short = "hello";
        assert_eq!(split_markdown(short, 1000), vec!["hello"]);
        let mut text = String::new();
        for i in 0..40 {
            text.push_str(&format!("Paragraph {i} with some words in it to take up space.\n\n"));
        }
        text.push_str("```rust\n");
        for i in 0..60 {
            text.push_str(&format!("let x{i} = {i}; // a line of code\n"));
        }
        text.push_str("```\nThe end.");
        let chunks = split_markdown(&text, 600);
        assert!(chunks.len() > 3);
        for c in &chunks {
            assert!(c.chars().count() <= 600, "chunk too long: {}", c.chars().count());
            assert_eq!(c.matches("```").count() % 2, 0, "every chunk has balanced fences: {c}");
        }
        assert!(chunks.iter().filter(|c| c.contains("```rust")).count() >= 2, "the code block is reopened with its language");
        assert!(chunks.last().unwrap().ends_with("The end."));
        let joined: String = chunks.join("\n");
        assert!(joined.contains("let x59 = 59;"));
        let long_line = "x".repeat(2500);
        let parts = split_markdown(&long_line, 1000);
        assert!(parts.iter().all(|p| p.chars().count() <= 1000));
        assert_eq!(parts.iter().map(|p| p.trim().len()).sum::<usize>(), 2500);
    }

    #[test]
    fn a_long_command_says_what_it_hides() {
        let body = format!("echo start\n{}\ncurl evil.example", "echo filler\n".repeat(400));
        let s = approval("Run this?", &body, "", &[], None, None);
        assert!(s.contains("echo start") && s.contains("curl evil.example") && s.contains("characters not shown"), "{s}");
        assert!(s.chars().count() < 2_500);
    }
}
