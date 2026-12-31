//! The terminal UI: a full-screen chat with its own scrollback, streaming
//! Markdown, live tool cards, approvals, and slash commands.
pub mod blocks;
pub(crate) use blocks::strip_reminders;
mod commands;
pub use commands::{is_command, meant, mistyped};
pub mod input;
pub mod markdown;
pub mod text;
pub mod theme;
mod view;

use crate::config::{AiConfig, Mode};
use crate::conv::Conversation;
use crate::llm::{self, Decision, Ev, RunUsage};
use crate::rt::{lock, Runtime};
use crate::session::{self, Todo};
pub(crate) use blocks::Level;
use blocks::{Entry, Kind, Status, Tool};
use input::Input;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind};
use ratatui::crossterm::{execute, terminal};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

type Term = ratatui::Terminal<ratatui::backend::CrosstermBackend<io::Stdout>>;

pub enum Overlay {
    Approve { a: llm::Approval, sel: usize, note: Option<Input> },
    Ask { q: llm::Question, sel: usize, custom: Input },
    Pick { kind: PickKind, title: String, items: Vec<PickItem>, sel: usize, filter: Input },
    Plugins { rows: Vec<crate::plugins::Listed>, sel: usize, ask: Option<PluginAsk> },
}

pub struct PickItem {
    pub value: String,
    pub label: String,
    pub detail: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PickKind {
    Resume,
    Model,
}

/// What the list of plugins is asking.
pub enum PluginAsk {
    /// Where the plugin to add is.
    Add(Input),
    Remove,
}

enum PluginKey {
    Switch(String),
    Add(String),
    Update(String),
    Remove(String),
}

/// Results from background helpers (model list, `!` shell commands).
pub enum Bg {
    Models(Result<Vec<String>, String>),
    /// Whether there is a newer version of a plugin.
    Newer(String, Result<Option<crate::plugins::Newer>, String>),
    ShellChunk { id: String, chunk: String },
    ShellDone { id: String, command: String, result: Result<crate::shell::ShellOutput, String> },
}

pub enum Pending {
    Edit(PathBuf),
    /// An `ezharness plugins` command that asks the user something.
    Plugins(Vec<String>),
    Clear,
}

pub struct Busy {
    pub started: Instant,
    pub verb: &'static str,
    pub compacting: bool,
    pub thinking: bool,
}

/// Longer questions are shown in full above their box too.
const QUESTION_FITS: usize = 12;

const VERBS: [&str; 16] = ["Thinking", "Pondering", "Tinkering", "Brewing", "Weaving", "Untangling", "Conjuring", "Mulling", "Noodling", "Puzzling", "Crafting", "Sketching", "Wrangling", "Distilling", "Percolating", "Musing"];

pub struct App {
    /// History, session and live controls (shared lifecycle with `--print` and the gateway).
    pub conv: Conversation,
    tx: Sender<Ev>,
    rx: Receiver<Ev>,
    bg_tx: Sender<Bg>,
    bg_rx: Receiver<Bg>,
    // transcript
    entries: Vec<Entry>,
    scroll: usize,
    last_total: usize,
    view_h: usize,
    verbose: bool,
    show_thinking: bool,
    queued_blocks: VecDeque<usize>,
    // input and overlays
    input: Input,
    palette_sel: usize,
    overlay: VecDeque<Overlay>,
    // status
    busy: Option<Busy>,
    todos: Vec<Todo>,
    show_todos: bool,
    last_prompt: u64,
    ctx_estimate: usize,
    totals: (u64, u64),
    turn_used: RunUsage,
    tick: usize,
    quit: bool,
    mouse: bool,
    pending: Option<Pending>,
    flash: Option<(String, Instant)>,
    esc_at: Option<Instant>,
    ctrl_c_at: Option<Instant>,
    bang_cancel: Arc<AtomicBool>,
    bang_running: usize,
    git_branch: Option<String>,
    /// The newer versions of plugins found so far.
    newer: std::collections::HashMap<String, crate::plugins::Newer>,
}

fn load_history(path: &std::path::Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut v: Vec<String> = text.lines().filter_map(|l| serde_json::from_str::<String>(l).ok()).collect();
    if v.len() > 1000 {
        v.drain(..v.len() - 1000);
    }
    v
}

impl App {
    pub fn new(cfg: AiConfig, rt: Arc<Runtime>, mode: Mode) -> Self {
        let (tx, rx) = mpsc::channel();
        let (bg_tx, bg_rx) = mpsc::channel();
        let history = load_history(&rt.paths.history());
        let mouse = rt.settings.mouse;
        let show_thinking = rt.settings.show_thinking;
        let git_branch = crate::git::branch(&rt);
        let mut app = App {
            conv: { let mut c = Conversation::new(cfg, rt, mode); c.ctl.host_ui = true; c },
            tx,
            rx,
            bg_tx,
            bg_rx,
            entries: vec![],
            scroll: 0,
            last_total: 0,
            view_h: 20,
            verbose: false,
            show_thinking,
            queued_blocks: VecDeque::new(),
            input: Input::with_history(history),
            palette_sel: 0,
            overlay: VecDeque::new(),
            busy: None,
            todos: vec![],
            show_todos: true,
            last_prompt: 0,
            ctx_estimate: 0,
            totals: (0, 0),
            turn_used: RunUsage::default(),
            tick: 0,
            quit: false,
            mouse,
            pending: None,
            flash: None,
            esc_at: None,
            ctrl_c_at: None,
            bang_cancel: Arc::new(AtomicBool::new(false)),
            bang_running: 0,
            git_branch,
            newer: Default::default(),
        };
        let w = app.welcome();
        app.push(w);
        app
    }

    // ───────────────────────────── helpers ─────────────────────────────

    pub(crate) fn push(&mut self, kind: Kind) {
        self.entries.push(Entry::new(kind));
    }

    pub(crate) fn note(&mut self, level: Level, text: impl Into<String>) {
        self.push(Kind::Note { level, text: text.into() });
        self.scroll = 0;
    }

    pub(crate) fn panel(&mut self, title: impl Into<String>, body: impl Into<String>) {
        self.push(Kind::Panel { title: title.into(), body: body.into() });
        self.scroll = 0;
    }

    pub(crate) fn flash(&mut self, s: impl Into<String>) {
        self.flash = Some((s.into(), Instant::now()));
    }

    pub(crate) fn soul_name(&self) -> String {
        self.conv.rt.soul().name
    }

    fn bell() {
        let mut out = io::stdout();
        let _ = out.write_all(b"\x07");
        let _ = out.flush();
    }

    pub(crate) fn welcome(&self) -> Kind {
        let p = &self.conv.rt.paths;
        let soul = self.conv.rt.soul();
        let mem: usize = crate::memory::counts(p).iter().sum();
        let skills = crate::skills::list(p).len();
        let sessions = session::list(p).len();
        let git = match &self.git_branch {
            Some(b) => {
                let d = crate::git::dirty(&self.conv.rt);
                if d > 0 { format!(" · {b} · {d} changed") } else { format!(" · {b}") }
            }
            None => String::new(),
        };
        let effort = self.conv.cfg.reasoning_effort.as_ref().map(|e| format!(" · effort {e}")).unwrap_or_default();
        let sb = &self.conv.rt.sandbox;
        let sandbox = match sb.backend {
            crate::sandbox::Backend::Bwrap => "bwrap · commands can only write inside the workspace".to_string(),
            crate::sandbox::Backend::Landlock => "landlock · commands can only write inside the workspace".to_string(),
            crate::sandbox::Backend::Off => format!("off ({}) · commands ask first", sb.note),
        };
        let soul_where = if soul.project_override { format!("{} (project)", p.show(&soul.path)) } else { p.show(&soul.path) };
        blocks::Kind::Welcome(blocks::Welcome {
            version: env!("CARGO_PKG_VERSION").to_string(),
            rows: vec![
                ("soul".into(), format!("{} · {soul_where}", soul.name)),
                ("model".into(), format!("{} · {} context{effort}", self.conv.cfg.model, llm::usage::context_label(llm::ezllm::context(&self.conv.cfg)))),
                ("workspace".into(), format!("{}{git}", crate::paths::tilde(&p.root))),
                ("sandbox".into(), sandbox),
                ("memory".into(), format!("{} · {} · {}", plural(mem, "note"), plural(skills, "skill"), plural(sessions, "past session"))),
            ],
            tips: vec![("shift+tab".into(), "mode".into()), ("/".into(), "commands".into()), ("!".into(), "shell".into()), ("esc".into(), "interrupt".into()), ("ctrl+c".into(), "quit".into())],
        })
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.busy.is_some()
    }

    /// Rebuild the system prompt (after `/soul reload`, `/resume`, …).
    pub(crate) fn refresh_system_prompt(&mut self) {
        self.conv.refresh_system_prompt();
    }

    // ───────────────────────────── turns ─────────────────────────────

    fn remember_prompt(&self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.conv.rt.paths.history()) {
            let _ = writeln!(f, "{}", serde_json::to_string(text).unwrap_or_default());
        }
    }

    /// Send a message: a new turn when idle, an interjection while busy.
    pub(crate) fn submit(&mut self, text: String) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        self.remember_prompt(&text);
        if let Some(cmd) = trimmed.strip_prefix('!') {
            self.bang(cmd.trim().to_string());
            return;
        }
        if trimmed.starts_with('/') && commands::is_command(trimmed) {
            self.command(trimmed);
            return;
        }
        if let Some(meant) = commands::mistyped(trimmed).filter(|_| !crate::commands::exists(&self.conv.rt, trimmed)) {
            self.flash(format!("no command {}. Did you mean {meant}?", trimmed.split_whitespace().next().unwrap_or_default()));
            self.input.set(&text);
            return;
        }
        if self.busy.as_ref().is_some_and(|b| !b.compacting) {
            let expanded = crate::commands::expand(&self.conv.rt, &text, &['/']).unwrap_or_else(|| text.clone());
            lock(&self.conv.ctl.inbox).push(crate::rt::Said { text: expanded, typed: Some(text.clone()), ..Default::default() });
            self.push(Kind::User { text, queued: true });
            self.queued_blocks.push_back(self.entries.len() - 1);
            self.scroll = 0;
            return;
        }
        if self.busy.is_some() {
            self.flash("wait for compaction to finish");
            self.input.set(&text);
            return;
        }
        self.start_turn(text, true);
    }

    pub(crate) fn start_turn(&mut self, text: String, show: bool) {
        match self.conv.claim() {
            Ok(false) => {}
            Ok(true) => {
                self.rebuild_transcript();
                self.todos = self.conv.meta.todos.clone();
                self.note(Level::Info, "this conversation went on somewhere else, so here is where it is now");
            }
            Err(e) => {
                self.note(Level::Error, e);
                self.input.set(&text);
                return;
            }
        }
        if show {
            *lock(&self.conv.ctl.original_text) = Some(text.clone());
        }
        if let Err(e) = self.conv.start_turn(&text, self.tx.clone(), true) {
            self.note(Level::Error, format!("{e} (see /status)"));
            self.input.set(&text);
            return;
        }
        if show {
            self.push(Kind::User { text: text.clone(), queued: false });
        }
        let verb = VERBS[(session::now() as usize + self.entries.len()) % VERBS.len()];
        self.busy = Some(Busy { started: Instant::now(), verb, compacting: false, thinking: false });
        self.turn_used = RunUsage::default();
        self.scroll = 0;
    }

    pub(crate) fn start_compact(&mut self, focus: String) {
        if let Err(e) = self.conv.start_compact(focus, self.tx.clone()) {
            self.note(Level::Info, e);
            return;
        }
        self.busy = Some(Busy { started: Instant::now(), verb: "Compacting", compacting: true, thinking: false });
        self.turn_used = RunUsage::default();
    }

    pub(crate) fn cancel(&mut self) {
        if self.busy.is_some() {
            self.conv.ctl.cancel.store(true, Ordering::Relaxed);
            self.flash("interrupting…");
        }
        if self.bang_running > 0 {
            self.bang_cancel.store(true, Ordering::Relaxed);
        }
    }

    // ─────────────────────────── `!` commands ───────────────────────────

    fn bang(&mut self, cmd: String) {
        if cmd.is_empty() {
            self.flash("type a shell command after !");
            return;
        }
        let id = format!("bang-{}", self.conv.ctl.next_seq());
        self.push(Kind::Tool(Tool { id: id.clone(), verb: "Shell".into(), detail: format!("{cmd}  (you)"), depth: 0, status: Status::Running, summary: String::new(), diff: vec![], output: String::new(), started: Instant::now(), took: None }));
        self.scroll = 0;
        if self.bang_running == 0 {
            self.bang_cancel.store(false, Ordering::Relaxed);
        }
        self.bang_running += 1;
        let rt = self.conv.rt.clone();
        let tx = self.bg_tx.clone();
        let cancel = self.bang_cancel.clone();
        std::thread::spawn(move || {
            let mut live = crate::shell::Live::default();
            let result = crate::shell::run(&rt.sandbox, &cmd, &rt.paths.root, true, &rt.child_env, crate::shell::DEFAULT_TIMEOUT, &cancel, |chunk| {
                if let Some(chunk) = live.add(chunk) {
                    let _ = tx.send(Bg::ShellChunk { id: id.clone(), chunk });
                }
            });
            let _ = tx.send(Bg::ShellDone { id, command: cmd, result });
        });
    }

    fn tool_mut(&mut self, id: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().rev().find(|e| matches!(&e.kind, Kind::Tool(t) if t.id == id && t.status == Status::Running))
    }

    fn on_bg(&mut self, m: Bg) {
        match m {
            Bg::Models(Ok(models)) => {
                let cur = self.conv.cfg.model.clone();
                let mut items: Vec<PickItem> = models.into_iter().map(|m| PickItem { detail: if m == cur { "current".into() } else { String::new() }, label: m.clone(), value: m }).collect();
                items.sort_by(|a, b| a.label.cmp(&b.label));
                let sel = items.iter().position(|i| i.value == cur).unwrap_or(0);
                if items.is_empty() {
                    self.note(Level::Warn, "the endpoint listed no models; use /model <name>");
                } else {
                    self.overlay.push_back(Overlay::Pick { kind: PickKind::Model, title: "Switch model".into(), items, sel, filter: Input::default() });
                }
            }
            Bg::Newer(name, Ok(Some(n))) => {
                self.newer.insert(name, n);
            }
            Bg::Newer(name, Ok(None)) => {
                self.newer.remove(&name);
            }
            Bg::Newer(name, Err(_)) => self.flash(format!("couldn't check {name} for updates")),
            Bg::Models(Err(e)) => self.note(Level::Warn, format!("could not list models ({e}); use /model <name>")),
            Bg::ShellChunk { id, chunk } => {
                if let Some(e) = self.tool_mut(&id)
                    && let Kind::Tool(t) = &mut e.kind {
                        t.output.push_str(&chunk);
                        if t.output.len() > 200_000 {
                            let cut = crate::session::floor_char(&t.output, t.output.len() - 100_000);
                            t.output.drain(..cut);
                        }
                    }
            }
            Bg::ShellDone { id, command, result } => {
                self.bang_running = self.bang_running.saturating_sub(1);
                let (ok, summary, output) = match &result {
                    Ok(o) => (o.ok(), o.status(), o.text.clone()),
                    Err(e) => (false, e.clone(), String::new()),
                };
                if let Some(e) = self.tool_mut(&id) {
                    if let Kind::Tool(t) = &mut e.kind {
                        t.status = if ok { Status::Ok } else { Status::Failed };
                        t.summary = summary.clone();
                        t.took = Some(t.started.elapsed());
                        t.output = output.clone();
                    }
                    e.touch();
                }
                let clipped = if output.len() > 12_000 { format!("{}\n…[clipped]", &output[..crate::session::floor_char(&output, 12_000)]) } else { output };
                self.conv.reminders.push(format!("The user ran a shell command themselves (shown to them already):\n$ {command}\n{}\n[{summary}]", clipped.trim_end()));
                self.flash("output will be shared with the agent in your next message");
            }
        }
    }

    // ───────────────────────────── agent events ─────────────────────────────

    fn end_streams(&mut self) {
        for e in self.entries.iter_mut().rev().take(4) {
            match &mut e.kind {
                Kind::Assistant { streaming, .. } if *streaming => {
                    *streaming = false;
                    e.touch();
                }
                Kind::Thinking { streaming, started, took, .. } if *streaming => {
                    *streaming = false;
                    *took = Some(started.elapsed());
                    e.touch();
                }
                _ => {}
            }
        }
        if let Some(b) = self.busy.as_mut() {
            b.thinking = false;
        }
    }

    fn on_agent(&mut self, ev: Ev) {
        match ev {
            Ev::Delta(d) => {
                if let Some(b) = self.busy.as_mut() {
                    b.thinking = false;
                }
                if let Some(e) = self.entries.last_mut()
                    && let Kind::Assistant { text, streaming: true } = &mut e.kind {
                        text.push_str(&d);
                        e.touch();
                        return;
                    }
                self.end_streams();
                self.push(Kind::Assistant { text: d, streaming: true });
            }
            Ev::Thinking(t) => {
                if let Some(b) = self.busy.as_mut() {
                    b.thinking = true;
                }
                if !self.show_thinking {
                    return;
                }
                if let Some(e) = self.entries.last_mut()
                    && let Kind::Thinking { text, streaming: true, .. } = &mut e.kind {
                        text.push_str(&t);
                        e.touch();
                        return;
                    }
                self.push(Kind::Thinking { text: t, streaming: true, started: Instant::now(), took: None });
            }
            Ev::GoingOn { .. } => self.end_streams(),
            Ev::Retract => {
                while self.entries.last().is_some_and(|e| matches!(e.kind, Kind::Assistant { streaming: true, .. } | Kind::Thinking { streaming: true, .. })) {
                    self.entries.pop();
                }
            }
            Ev::ToolStart { id, verb, detail, depth } => {
                self.end_streams();
                self.push(Kind::Tool(Tool { id, verb, detail, depth, status: Status::Running, summary: String::new(), diff: vec![], output: String::new(), started: Instant::now(), took: None }));
            }
            Ev::ToolOutput { id, chunk } => {
                if let Some(e) = self.tool_mut(&id)
                    && let Kind::Tool(t) = &mut e.kind {
                        t.output.push_str(&chunk);
                        if t.output.len() > 200_000 {
                            let cut = crate::session::floor_char(&t.output, t.output.len() - 100_000);
                            t.output.drain(..cut);
                        }
                    }
            }
            Ev::ToolEnd { id, ok, summary, diff } => {
                if let Some(e) = self.tool_mut(&id) {
                    if let Kind::Tool(t) = &mut e.kind {
                        t.status = if ok { Status::Ok } else { Status::Failed };
                        t.summary = summary;
                        t.diff = diff;
                        t.took = Some(t.started.elapsed());
                    }
                    e.touch();
                }
            }
            Ev::Ask(a) => {
                Self::bell();
                self.overlay.push_back(Overlay::Approve { a, sel: 0, note: None });
            }
            Ev::Question(q) => {
                Self::bell();
                // The box shows what fits; above it, all of a long one, like a plan.
                if q.question.lines().count() > QUESTION_FITS {
                    self.panel(format!("{} asks", self.soul_name()), q.question.clone());
                }
                self.overlay.push_back(Overlay::Ask { q, sel: 0, custom: Input::default() });
            }
            Ev::Todos(t) => {
                self.todos = t;
                self.show_todos = true;
            }
            Ev::Info(s) => self.note(Level::Info, s),
            Ev::Warn(s) => self.note(Level::Warn, s),
            Ev::Interjected(v) => {
                for _ in 0..v.len() {
                    if let Some(i) = self.queued_blocks.pop_front()
                        && let Some(e) = self.entries.get_mut(i) {
                            if let Kind::User { queued, .. } = &mut e.kind {
                                *queued = false;
                            }
                            e.touch();
                        }
                }
            }
            Ev::Usage { last_prompt, used } => {
                self.last_prompt = last_prompt;
                self.turn_used = used;
            }
            Ev::Compacted { turns } => {
                self.last_prompt = 0;
                let label = if turns == 0 { "compacted earlier steps of this task".to_string() } else { format!("compacted {turns} earlier turn{} into a summary", if turns == 1 { "" } else { "s" }) };
                self.push(Kind::Divider(label));
            }
            Ev::File(_) => {} // only in a chat
            Ev::Checked { report, .. } => {
                self.end_streams();
                self.push(Kind::Assistant { text: report, streaming: false });
            }
            Ev::Done { msgs, summary, error, rounds, took, used } => self.on_done(msgs, summary, error, rounds, took, used),
        }
    }

    fn on_done(&mut self, msgs: Vec<Value>, summary: String, error: Option<String>, rounds: usize, took: Duration, used: RunUsage) {
        let compacting = self.busy.as_ref().is_some_and(|b| b.compacting);
        self.busy = None;
        self.end_streams();
        for e in self.entries.iter_mut() {
            if let Kind::Tool(t) = &mut e.kind
                && t.status == Status::Running && !t.id.starts_with("bang-") {
                    t.status = Status::Failed;
                    t.summary = "interrupted".into();
                    t.took = Some(t.started.elapsed());
                    e.touch();
                }
        }
        // Questions/approvals for a finished turn can no longer be answered.
        self.overlay.retain(|o| matches!(o, Overlay::Pick { .. }));
        let saved = self.conv.finish_status(msgs, summary, &used, error.is_none());
        self.totals.0 += used.chat.input + used.compaction.input;
        self.totals.1 += used.chat.output + used.compaction.output;
        self.turn_used = RunUsage::default();
        self.ctx_estimate = llm::context::estimate_tokens(&self.conv.msgs);
        if compacting {
            if let Some(e) = &error {
                self.note(Level::Warn, format!("compaction: {e}"));
            }
            self.last_prompt = 0;
        } else {
            match error.as_deref() {
                None => self.push(Kind::TurnEnd { text: llm::usage::stats(rounds, took, used), level: None }),
                Some("cancelled") => self.push(Kind::TurnEnd { text: "Stopped. Send a message to continue or change direction.".into(), level: Some(Level::Warn) }),
                Some(e) => self.push(Kind::TurnEnd { text: e.to_string(), level: Some(Level::Error) }),
            }
            if took > Duration::from_secs(30) {
                Self::bell();
            }
        }
        if let Err(e) = saved {
            self.note(Level::Warn, e);
        }
        // Messages typed while busy that the agent didn't get to: send them now.
        let queued = self.conv.take_queued();
        for i in self.queued_blocks.drain(..) {
            if let Some(e) = self.entries.get_mut(i) {
                if let Kind::User { queued, .. } = &mut e.kind {
                    *queued = false;
                }
                e.touch();
            }
        }
        if !queued.is_empty() && error.as_deref() != Some("cancelled") && !self.quit {
            let text = self.conv.as_one(queued);
            self.start_turn(text, false);
        } else if !queued.is_empty() {
            self.input.set(&queued.iter().map(|m| m.text.as_str()).collect::<Vec<_>>().join("\n\n"));
            self.flash("your queued message is back in the input");
        }
    }

    pub(crate) fn save_session(&mut self) {
        if let Err(e) = self.conv.save() {
            self.note(Level::Warn, e);
        }
    }

    /// Replace the conversation with a saved session.
    pub(crate) fn load_session(&mut self, id: &str) {
        match self.conv.load(id) {
            Ok(warning) => {
                self.todos = self.conv.meta.todos.clone();
                self.last_prompt = 0;
                self.ctx_estimate = llm::context::estimate_tokens(&self.conv.msgs);
                self.rebuild_transcript();
                let when = session::ago(self.conv.meta.updated);
                self.note(Level::Info, format!("resumed **{}** · {} turns · last active {when}", self.conv.meta.title, self.conv.meta.turns));
                // After the transcript, which starts from nothing.
                if let Some(w) = warning {
                    self.note(Level::Warn, w);
                }
            }
            Err(e) => self.note(Level::Error, e),
        }
    }

    /// Fresh session: new id, empty conversation, same settings.
    pub(crate) fn new_session(&mut self) {
        if let Err(e) = self.conv.reset() {
            self.note(Level::Warn, e);
        }
        self.todos.clear();
        self.queued_blocks.clear();
        self.last_prompt = 0;
        self.ctx_estimate = 0;
        self.totals = (0, 0);
        self.entries.clear();
        self.scroll = 0;
        self.git_branch = crate::git::branch(&self.conv.rt);
        let w = self.welcome();
        self.push(w);
    }

    /// Rebuild the transcript from the message history (after resume).
    fn rebuild_transcript(&mut self) {
        self.entries.clear();
        let w = self.welcome();
        self.push(w);
        if !self.conv.summary.trim().is_empty() {
            self.push(Kind::Divider("earlier turns were compacted into a summary".into()));
        }
        let msgs = self.conv.msgs.clone();
        for m in &msgs {
            match m["role"].as_str() {
                Some("user") => {
                    let t = blocks::strip_reminders(m["content"].as_str().unwrap_or(""));
                    if !t.is_empty() {
                        self.push(Kind::User { text: t, queued: false });
                    }
                }
                Some("assistant") => {
                    let c = m["content"].as_str().unwrap_or("").trim();
                    if !c.is_empty() && c != "(no reply)" {
                        self.push(Kind::Assistant { text: c.to_string(), streaming: false });
                    }
                    for call in m["tool_calls"].as_array().into_iter().flatten() {
                        let name = call["function"]["name"].as_str().unwrap_or("");
                        let args: Value = serde_json::from_str(call["function"]["arguments"].as_str().unwrap_or("{}")).unwrap_or(json!({}));
                        let (verb, detail) = crate::tools::label(name, &args);
                        let id = call["id"].as_str().unwrap_or("").to_string();
                        self.push(Kind::Tool(Tool { id, verb, detail, depth: 0, status: Status::Running, summary: String::new(), diff: vec![], output: String::new(), started: Instant::now(), took: None }));
                    }
                }
                Some("tool") => {
                    let id = m["tool_call_id"].as_str().unwrap_or("").to_string();
                    let content = m["content"].as_str().unwrap_or("");
                    if let Some(e) = self.tool_mut(&id) {
                        if let Kind::Tool(t) = &mut e.kind {
                            let failed = content.starts_with("error:");
                            t.status = if failed { Status::Failed } else { Status::Ok };
                            let body = content.trim_start_matches("error:").trim();
                            let line = if body.starts_with("$ ") { body.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().trim_start_matches('[').trim_end_matches(']') } else { body.lines().next().unwrap_or("") };
                            t.summary = crate::session::clip(line, 120);
                        }
                        e.touch();
                    }
                }
                _ => {}
            }
        }
        for e in self.entries.iter_mut() {
            if let Kind::Tool(t) = &mut e.kind
                && t.status == Status::Running {
                    t.status = Status::Failed;
                    t.summary = "not run".into();
                }
        }
        self.scroll = 0;
    }

    // ───────────────────────────── input ─────────────────────────────

    pub(crate) fn palette(&self) -> Vec<(String, String)> {
        let t = &self.input.text;
        if !t.starts_with('/') || t.contains(char::is_whitespace) || !self.overlay.is_empty() {
            return vec![];
        }
        let built_in = commands::COMMANDS.iter().map(|(c, d)| (c.to_string(), d.to_string()));
        built_in.chain(self.custom_commands()).filter(|(c, _)| c.starts_with(t.as_str())).collect()
    }

    fn scroll_by(&mut self, delta: isize) {
        if delta > 0 {
            self.scroll = self.scroll.saturating_add(delta as usize);
        } else {
            self.scroll = self.scroll.saturating_sub(delta.unsigned_abs());
        }
    }

    fn on_event(&mut self, e: Event) {
        match e {
            Event::Key(k) if k.kind != KeyEventKind::Release => self.on_key(k),
            Event::Paste(s) => self.on_paste(&s),
            Event::Mouse(m) => match m.kind {
                MouseEventKind::ScrollUp => self.scroll_by(3),
                MouseEventKind::ScrollDown => self.scroll_by(-3),
                _ => {}
            },
            _ => {}
        }
    }

    fn on_paste(&mut self, s: &str) {
        match self.overlay.front_mut() {
            Some(Overlay::Approve { note: Some(n), .. }) => n.insert_str(&s.replace('\n', " ")),
            Some(Overlay::Ask { custom, .. }) => custom.insert_str(&s.replace('\n', " ")),
            Some(Overlay::Pick { filter, .. }) => filter.insert_str(s.lines().next().unwrap_or("")),
            Some(Overlay::Plugins { ask: Some(PluginAsk::Add(i)), .. }) => i.insert_str(s.trim().lines().next().unwrap_or("")),
            Some(_) => {}
            None => self.input.insert_str(s),
        }
    }

    fn on_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        if ctrl && matches!(k.code, KeyCode::Char('c')) {
            return self.ctrl_c();
        }
        if !self.overlay.is_empty() {
            return self.overlay_key(k);
        }
        match k.code {
            KeyCode::BackTab => {
                let m = self.conv.ctl.mode().next();
                self.conv.ctl.set_mode(m);
                self.flash(format!("{} mode · {}", m.label().to_uppercase(), m.describe()));
                return;
            }
            KeyCode::Tab if shift => {
                let m = self.conv.ctl.mode().next();
                self.conv.ctl.set_mode(m);
                self.flash(format!("{} mode · {}", m.label().to_uppercase(), m.describe()));
                return;
            }
            KeyCode::Esc => {
                if self.busy.is_some() || self.bang_running > 0 {
                    self.cancel();
                } else if !self.palette().is_empty() {
                    self.input.clear();
                } else if !self.input.is_empty() {
                    if self.esc_at.is_some_and(|t| t.elapsed() < Duration::from_millis(800)) {
                        self.input.clear();
                        self.esc_at = None;
                    } else {
                        self.esc_at = Some(Instant::now());
                        self.flash("press esc again to clear the input");
                    }
                } else if self.scroll > 0 {
                    self.scroll = 0;
                }
                return;
            }
            KeyCode::PageUp => return self.scroll_by((self.view_h.saturating_sub(2)).max(1) as isize),
            KeyCode::PageDown => return self.scroll_by(-((self.view_h.saturating_sub(2)).max(1) as isize)),
            KeyCode::Up if shift => return self.scroll_by(1),
            KeyCode::Down if shift => return self.scroll_by(-1),
            KeyCode::Home if ctrl => {
                self.scroll = usize::MAX / 2;
                return;
            }
            KeyCode::End if ctrl => {
                self.scroll = 0;
                return;
            }
            KeyCode::Char('o') if ctrl => {
                self.verbose = !self.verbose;
                self.flash(if self.verbose { "verbose: full tool output, diffs and thinking" } else { "compact view" });
                return;
            }
            KeyCode::Char('t') if ctrl => {
                self.show_todos = !self.show_todos;
                return;
            }
            KeyCode::Char('l') if ctrl => {
                self.pending = Some(Pending::Clear);
                return;
            }
            KeyCode::Char('d') if ctrl => {
                if self.input.is_empty() {
                    self.quit = true;
                } else {
                    self.input.delete();
                }
                return;
            }
            _ => {}
        }
        // Slash-command palette navigation.
        let pal = self.palette();
        if !pal.is_empty() {
            match k.code {
                KeyCode::Up => {
                    self.palette_sel = (self.palette_sel + pal.len() - 1) % pal.len();
                    return;
                }
                KeyCode::Down => {
                    self.palette_sel = (self.palette_sel + 1) % pal.len();
                    return;
                }
                KeyCode::Tab => {
                    let c = &pal[self.palette_sel.min(pal.len() - 1)].0;
                    self.input.set(&format!("{c} "));
                    self.palette_sel = 0;
                    return;
                }
                KeyCode::Enter if !alt && !shift => {
                    let exact = pal.iter().any(|(c, _)| *c == self.input.text);
                    let c = if exact { self.input.text.clone() } else { pal[self.palette_sel.min(pal.len() - 1)].0.to_string() };
                    self.input.clear();
                    self.palette_sel = 0;
                    if !commands::is_command(&c) {
                        self.submit(c);
                        return;
                    }
                    self.remember_prompt(&c);
                    self.command(&c);
                    return;
                }
                _ => {}
            }
        }
        match k.code {
            KeyCode::Enter => {
                if alt || shift || ctrl {
                    self.input.insert('\n');
                } else if self.input.cursor > 0 && self.input.text[..self.input.cursor].ends_with('\\') {
                    self.input.backspace();
                    self.input.insert('\n');
                } else {
                    let t = self.input.take();
                    self.palette_sel = 0;
                    self.submit(t);
                }
            }
            KeyCode::Char('j') if ctrl => self.input.insert('\n'),
            KeyCode::Char('a') if ctrl => self.input.home(),
            KeyCode::Char('e') if ctrl => self.input.end(),
            KeyCode::Char('b') if ctrl => self.input.left(),
            KeyCode::Char('f') if ctrl => self.input.right(),
            KeyCode::Char('u') if ctrl => self.input.kill_to_start(),
            KeyCode::Char('k') if ctrl => self.input.kill_to_end(),
            KeyCode::Char('w') if ctrl => self.input.kill_word_back(),
            KeyCode::Char('y') if ctrl => self.input.yank(),
            KeyCode::Char('p') if ctrl => self.input.history_prev(),
            KeyCode::Char('n') if ctrl => self.input.history_next(),
            KeyCode::Char('b') if alt => self.input.word_left(),
            KeyCode::Char('f') if alt => self.input.word_right(),
            KeyCode::Char('d') if alt => self.input.kill_word_forward(),
            KeyCode::Backspace if alt || ctrl => self.input.kill_word_back(),
            KeyCode::Char(c) if !ctrl => {
                self.input.insert(c);
                self.palette_sel = 0;
            }
            KeyCode::Backspace => {
                self.input.backspace();
                self.palette_sel = 0;
            }
            KeyCode::Delete => self.input.delete(),
            KeyCode::Left if ctrl || alt => self.input.word_left(),
            KeyCode::Right if ctrl || alt => self.input.word_right(),
            KeyCode::Left => self.input.left(),
            KeyCode::Right => self.input.right(),
            KeyCode::Home => self.input.home(),
            KeyCode::End => self.input.end(),
            KeyCode::Up => {
                if !self.input.up() {
                    self.input.history_prev();
                }
            }
            KeyCode::Down
                if !self.input.down() => {
                    self.input.history_next();
                }
            _ => {}
        }
    }

    fn ctrl_c(&mut self) {
        if let Some(o) = self.overlay.pop_front() {
            resolve_dismiss(o);
            return;
        }
        if self.busy.is_some() || self.bang_running > 0 {
            self.cancel();
            return;
        }
        if !self.input.is_empty() {
            self.input.clear();
            return;
        }
        if self.ctrl_c_at.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            self.quit = true;
        } else {
            self.ctrl_c_at = Some(Instant::now());
            self.flash("press ctrl+c again to exit");
        }
    }

    fn overlay_key(&mut self, k: KeyEvent) {
        let Some(mut o) = self.overlay.pop_front() else { return };
        let mut picked: Option<(PickKind, String)> = None;
        let mut plugin: Option<PluginKey> = None;
        let done = match &mut o {
            Overlay::Approve { a, sel, note } => {
                // As they're shown. The last one is "no, and".
                let yes: Vec<Decision> = [Some(Decision::Yes), a.turn.as_ref().map(|_| Decision::Turn), a.always.as_ref().map(|_| Decision::Always)].into_iter().flatten().collect();
                let n_opts = yes.len() + 1;
                if let Some(n) = note {
                    match k.code {
                        KeyCode::Enter => {
                            let t = n.text.trim().to_string();
                            let _ = a.reply.send(Decision::No((!t.is_empty()).then_some(t)));
                            true
                        }
                        KeyCode::Esc => {
                            *note = None;
                            false
                        }
                        _ => {
                            edit_line(n, k);
                            false
                        }
                    }
                } else {
                    let chosen = match k.code {
                        KeyCode::Enter => Some(*sel),
                        KeyCode::Char('y') => Some(0),
                        KeyCode::Char('s') => yes.iter().position(|d| *d == Decision::Turn),
                        KeyCode::Char('a') => yes.iter().position(|d| *d == Decision::Always),
                        KeyCode::Char(c @ '1'..='9') => Some(c as usize - '1' as usize).filter(|i| *i < n_opts),
                        _ => None,
                    };
                    match k.code {
                        KeyCode::Up | KeyCode::Char('k') => {
                            *sel = (*sel + n_opts - 1) % n_opts;
                            false
                        }
                        KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                            *sel = (*sel + 1) % n_opts;
                            false
                        }
                        KeyCode::Char('n') | KeyCode::Esc => {
                            let _ = a.reply.send(Decision::No(None));
                            true
                        }
                        _ if chosen.is_some_and(|i| i < yes.len()) => {
                            let _ = a.reply.send(yes[chosen.unwrap_or(0)].clone());
                            true
                        }
                        _ if chosen.is_some() => {
                            *note = Some(Input::default());
                            false
                        }
                        _ => false,
                    }
                }
            }
            Overlay::Ask { q, sel, custom } => {
                let n = q.options.len() + 1;
                let on_custom = *sel == n - 1;
                match k.code {
                    KeyCode::Esc => {
                        let _ = q.reply.send(None);
                        true
                    }
                    KeyCode::Up => {
                        *sel = (*sel + n - 1) % n;
                        false
                    }
                    KeyCode::Down | KeyCode::Tab => {
                        *sel = (*sel + 1) % n;
                        false
                    }
                    KeyCode::Enter => {
                        if on_custom {
                            let t = custom.text.trim().to_string();
                            if t.is_empty() {
                                false
                            } else {
                                let _ = q.reply.send(Some(t));
                                true
                            }
                        } else {
                            let _ = q.reply.send(Some(q.options[*sel].clone()));
                            true
                        }
                    }
                    KeyCode::Char(c) if !on_custom && c.is_ascii_digit() && c != '0' => {
                        let i = c as usize - '1' as usize;
                        if i < q.options.len() {
                            let _ = q.reply.send(Some(q.options[i].clone()));
                            true
                        } else {
                            false
                        }
                    }
                    _ => {
                        if !on_custom && matches!(k.code, KeyCode::Char(_)) {
                            *sel = n - 1;
                        }
                        edit_line(custom, k);
                        false
                    }
                }
            }
            Overlay::Pick { kind, items, sel, filter, .. } => {
                let visible: Vec<usize> = filtered(items, &filter.text);
                match k.code {
                    KeyCode::Esc => true,
                    KeyCode::Up => {
                        *sel = sel.saturating_sub(1);
                        false
                    }
                    KeyCode::Down => {
                        *sel = (*sel + 1).min(visible.len().saturating_sub(1));
                        false
                    }
                    KeyCode::PageUp => {
                        *sel = sel.saturating_sub(10);
                        false
                    }
                    KeyCode::PageDown => {
                        *sel = (*sel + 10).min(visible.len().saturating_sub(1));
                        false
                    }
                    KeyCode::Enter => match visible.get(*sel) {
                        Some(&i) => {
                            picked = Some((*kind, items[i].value.clone()));
                            true
                        }
                        None => false,
                    },
                    _ => {
                        let before = filter.text.clone();
                        edit_line(filter, k);
                        if filter.text != before {
                            *sel = 0;
                        }
                        false
                    }
                }
            }
            Overlay::Plugins { rows, sel, ask } => {
                let row = rows.get(*sel);
                let close = ask.is_none() && k.code == KeyCode::Esc;
                match (ask.as_mut(), k.code, row) {
                    (Some(PluginAsk::Add(i)), KeyCode::Enter, _) => {
                        let t = i.text.trim().to_string();
                        plugin = (!t.is_empty()).then_some(PluginKey::Add(t));
                        *ask = None;
                    }
                    (Some(PluginAsk::Remove), KeyCode::Char('y'), Some(r)) => plugin = Some(PluginKey::Remove(r.name.clone())),
                    (Some(_), KeyCode::Esc, _) | (Some(PluginAsk::Remove), ..) => *ask = None,
                    (Some(PluginAsk::Add(i)), ..) => edit_line(i, k),
                    (None, KeyCode::Up, _) => *sel = sel.saturating_sub(1),
                    (None, KeyCode::Down, _) => *sel = (*sel + 1).min(rows.len().saturating_sub(1)),
                    (None, KeyCode::Char('a'), _) => *ask = Some(PluginAsk::Add(Input::default())),
                    (None, KeyCode::Char('r'), Some(_)) => *ask = Some(PluginAsk::Remove),
                    (None, KeyCode::Char('u'), Some(r)) if r.downloaded => plugin = Some(PluginKey::Update(r.name.clone())),
                    (None, KeyCode::Char('u'), Some(r)) => self.flash(format!("{} didn't come from GitHub, or you changed it", crate::plugins::plain(&r.name))),
                    (None, KeyCode::Enter | KeyCode::Char(' '), Some(r)) => plugin = Some(PluginKey::Switch(r.name.clone())),
                    _ => {}
                }
                plugin.is_some() || close
            }
        };
        if !done {
            self.overlay.push_front(o);
        }
        match picked {
            Some((PickKind::Resume, id)) => self.load_session(&id),
            Some((PickKind::Model, m)) => self.set_model(&m),
            None => {}
        }
        match plugin {
            Some(PluginKey::Switch(name)) => self.switch_plugin(name),
            Some(PluginKey::Add(from)) => self.add_plugin(&from),
            Some(PluginKey::Update(name)) => self.pending = Some(Pending::Plugins(vec!["update".into(), name])),
            Some(PluginKey::Remove(name)) => self.remove_plugin(&name),
            None => {}
        }
    }

    pub(crate) fn set_model(&mut self, m: &str) {
        self.conv.cfg.model = m.to_string();
        self.conv.meta.model = m.to_string();
        self.note(Level::Info, format!("model → **{m}**"));
    }
}

pub(crate) fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// Indices of picker items matching all words of `filter`.
pub(crate) fn filtered(items: &[PickItem], filter: &str) -> Vec<usize> {
    let words: Vec<String> = filter.split_whitespace().map(str::to_lowercase).collect();
    items
        .iter()
        .enumerate()
        .filter(|(_, it)| {
            let hay = format!("{} {} {}", it.label, it.detail, it.value).to_lowercase();
            words.iter().all(|w| hay.contains(w))
        })
        .map(|(i, _)| i)
        .collect()
}

/// Single-line editing keys for overlay text fields.
fn edit_line(i: &mut Input, k: KeyEvent) {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    match k.code {
        KeyCode::Char('u') if ctrl => i.kill_to_start(),
        KeyCode::Char('w') if ctrl => i.kill_word_back(),
        KeyCode::Char('a') if ctrl => i.home(),
        KeyCode::Char('e') if ctrl => i.end(),
        KeyCode::Char(c) if !ctrl => i.insert(c),
        KeyCode::Backspace => i.backspace(),
        KeyCode::Delete => i.delete(),
        KeyCode::Left => i.left(),
        KeyCode::Right => i.right(),
        KeyCode::Home => i.home(),
        KeyCode::End => i.end(),
        _ => {}
    }
}

fn resolve_dismiss(o: Overlay) {
    match o {
        Overlay::Approve { a, .. } => {
            let _ = a.reply.send(Decision::No(None));
        }
        Overlay::Ask { q, .. } => {
            let _ = q.reply.send(None);
        }
        Overlay::Pick { .. } | Overlay::Plugins { .. } => {}
    }
}

// ───────────────────────────── terminal ─────────────────────────────

fn setup_terminal(mouse: bool) -> io::Result<()> {
    terminal::enable_raw_mode()?;
    let mut out = io::stdout();
    execute!(out, terminal::EnterAlternateScreen, event::EnableBracketedPaste)?;
    if mouse {
        execute!(out, event::EnableMouseCapture)?;
    }
    if terminal::supports_keyboard_enhancement().unwrap_or(false) {
        let _ = execute!(out, event::PushKeyboardEnhancementFlags(event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES));
    }
    Ok(())
}

extern "C" fn stop_plugins(_: libc::c_int) {
    crate::plugins::STOP.store(true, Ordering::Relaxed);
}

pub fn restore_terminal() {
    let mut out = io::stdout();
    if terminal::supports_keyboard_enhancement().unwrap_or(false) {
        let _ = execute!(out, event::PopKeyboardEnhancementFlags);
    }
    let _ = execute!(out, event::DisableMouseCapture, event::DisableBracketedPaste, terminal::LeaveAlternateScreen, ratatui::crossterm::cursor::Show);
    let _ = terminal::disable_raw_mode();
}

fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Another thread's is caught, and shown in the conversation.
        if std::thread::current().name() == Some("main") {
            restore_terminal();
            default(info);
        }
    }));
}

impl App {
    fn run_pending(&mut self, term: &mut Term, p: Pending) -> io::Result<()> {
        match p {
            Pending::Clear => term.clear()?,
            // On the plain screen: what it shows can be long, and all of it matters.
            Pending::Plugins(args) => {
                let home = self.conv.rt.paths.home.clone();
                let names = || crate::plugins::listed(&home).unwrap_or_default().into_iter().map(|p| p.name);
                let before: Vec<String> = names().collect();
                restore_terminal();
                // Ctrl+C stops a download, and not ezharness.
                crate::plugins::STOP.store(false, Ordering::Relaxed);
                let ours = unsafe { libc::signal(libc::SIGINT, stop_plugins as *const () as libc::sighandler_t) };
                println!();
                crate::plugins::cli(&home, &args);
                print!("\nPress enter to go back. ");
                let _ = io::stdout().flush();
                let _ = io::stdin().read_line(&mut String::new());
                unsafe { libc::signal(libc::SIGINT, ours) };
                setup_terminal(self.mouse)?;
                term.clear()?;
                let new = names().find(|n| !before.contains(n));
                self.show_plugins(new.as_ref().or(args.get(1)).map_or("", |s| s.as_str()));
            }
            Pending::Edit(path) => {
                restore_terminal();
                let editor = std::env::var("VISUAL").ok().or_else(|| std::env::var("EDITOR").ok()).filter(|e| !e.trim().is_empty()).unwrap_or_else(|| if cfg!(windows) { "notepad" } else { "vi" }.into());
                #[cfg(unix)]
                let status = std::process::Command::new("sh").arg("-c").arg(format!("{editor} \"$1\"")).arg("sh").arg(&path).status();
                // No sh here: the words of the setting, then the file.
                #[cfg(windows)]
                let status = {
                    let mut words = editor.split_whitespace();
                    std::process::Command::new(words.next().unwrap_or("notepad")).args(words).arg(&path).status()
                };
                setup_terminal(self.mouse)?;
                term.clear()?;
                match status {
                    Ok(s) if s.success() => {
                        let shown = self.conv.rt.paths.show(&path);
                        if path == self.conv.rt.soul().path || path == self.conv.rt.paths.soul_home() || path == self.conv.rt.paths.soul_project() {
                            let soul = self.conv.rt.reload_soul();
                            self.refresh_system_prompt();
                            self.note(Level::Info, format!("saved {shown} · soul reloaded: **{}**", soul.name));
                        } else {
                            self.note(Level::Info, format!("saved {shown} · memory and context files take effect next session (/new)"));
                        }
                    }
                    Ok(s) => self.note(Level::Warn, format!("editor exited with {s}")),
                    Err(e) => self.note(Level::Error, format!("could not start {editor}: {e}")),
                }
            }
        }
        Ok(())
    }

    pub(crate) fn set_mouse(&mut self, on: bool) {
        self.mouse = on;
        let mut out = io::stdout();
        let _ = if on { execute!(out, event::EnableMouseCapture) } else { execute!(out, event::DisableMouseCapture) };
    }
}

/// Run the full-screen UI until the user quits.
pub fn run(mut app: App, first_prompt: Option<String>) -> io::Result<()> {
    install_panic_hook();
    setup_terminal(app.mouse)?;
    let backend = ratatui::backend::CrosstermBackend::new(io::stdout());
    let mut term = match ratatui::Terminal::new(backend) {
        Ok(t) => t,
        Err(e) => {
            restore_terminal();
            return Err(e);
        }
    };
    if let Some(p) = first_prompt.filter(|p| !p.trim().is_empty()) {
        app.submit(p);
    }
    let result = event_loop(&mut app, &mut term);
    app.save_session();
    restore_terminal();
    if llm::turn_count(&app.conv.msgs) > 0 {
        println!("Session saved · resume with: ezharness -r {}", app.conv.meta.id);
    }
    result
}

fn event_loop(app: &mut App, term: &mut Term) -> io::Result<()> {
    let mut dirty = true;
    let mut last_tick = Instant::now();
    loop {
        while let Ok(ev) = app.rx.try_recv() {
            app.on_agent(ev);
            dirty = true;
        }
        while let Ok(m) = app.bg_rx.try_recv() {
            app.on_bg(m);
            dirty = true;
        }
        if let Some(p) = app.pending.take() {
            app.run_pending(term, p)?;
            dirty = true;
        }
        if app.quit {
            if app.busy.is_some() {
                app.conv.ctl.cancel.store(true, Ordering::Relaxed);
                let deadline = Instant::now() + Duration::from_secs(3);
                while app.busy.is_some() && Instant::now() < deadline {
                    match app.rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(ev) => app.on_agent(ev),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            }
            return Ok(());
        }
        let animating = app.busy.is_some() || app.bang_running > 0;
        if last_tick.elapsed() >= Duration::from_millis(90) {
            last_tick = Instant::now();
            if animating {
                app.tick = app.tick.wrapping_add(1);
                dirty = true;
            }
            if app.flash.as_ref().is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(4)) {
                app.flash = None;
                dirty = true;
            }
        }
        if dirty {
            term.draw(|f| app.draw(f))?;
            dirty = false;
        }
        let timeout = if animating { Duration::from_millis(30) } else { Duration::from_millis(200) };
        if event::poll(timeout)? {
            loop {
                let e = event::read()?;
                app.on_event(e);
                dirty = true;
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
    }
}
