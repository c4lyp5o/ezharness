//! Memory plugins: other memories next to ezharness's own, such as Mem0 or
//! Hindsight. A plugin's `memory` program gets one JSON request on its stdin
//! each time it runs, in the same sandbox as plugin tools, with a folder of
//! its own as `/data`:
//!
//! - `retain`: the owner's finished turns, oldest first, from before the
//!   plugin was enabled too. Never another person's chat.
//! - `recall`: what it remembers about the user's message. It comes up with
//!   ezharness's own evidence, before the agent sees the message.
//! - `forget`: what the owner forgot or deleted, or everything.
//! - `export`: all it keeps, for the owner to look at.
//!
//! What it recalls comes up only if every message it cites may come up there,
//! and not when those messages are already in front of the agent. How far each
//! plugin got is in `memory-plugins.json`.
use crate::config::AiConfig;
use crate::llm::{Ev, Turn};
use crate::native_memory::{self as store, share};
use crate::paths::Paths;
use crate::plugins::{self, Memory, Plugin};
use crate::rt::{lock, Controls, Runtime};
use crate::sandbox::{Confined, Sandbox};
use crate::session::{self, clip};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use crate::os::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Of the requests: the contract's version.
const VERSION: u32 = 1;
/// Before the user's message, what isn't back by then is left out.
pub const RECALL_WAIT: Duration = Duration::from_secs(5);
/// Turns in one request to retain.
const PAGE: usize = 16;
/// The most of one message that a plugin gets.
const MESSAGE: usize = 8_000;
/// The most of one memory that comes up.
const NOTE: usize = 400;
/// What a running ezharness gives at a time, before the next turn's wake.
const PAGES_AT_ONCE: usize = 32;
/// References in one request to forget.
const FORGET_PAGE: usize = 500;

/// What a memory program needs to run.
pub struct Host<'a> {
    pub paths: &'a Paths,
    pub sandbox: &'a Sandbox,
    /// `EZHARNESS_NO_RUN_COMMANDS` isn't set.
    pub run_commands: bool,
    /// `EZHARNESS_WEB` isn't 0.
    pub web: bool,
}

fn memories(plugins: &[Plugin]) -> Vec<&Memory> {
    plugins.iter().filter_map(|p| p.memory.as_ref()).collect()
}

/// Run the program once with this request. What it prints is JSON, or nothing.
fn call(h: &Host, m: &Memory, mut request: Value, wait: Duration, cancel: &AtomicBool) -> Result<Value, String> {
    if !h.run_commands {
        return Err("running programs is turned off (EZHARNESS_NO_RUN_COMMANDS)".into());
    }
    if m.access.network && !h.web {
        return Err("it uses the network, and web access is turned off (EZHARNESS_WEB=0)".into());
    }
    // No MCP server's name starts with a dot.
    let data = crate::mcp::data_folder(&h.paths.home, &m.plugin, ".memory")?;
    let argv = [std::path::Path::new("/plugin").join(&m.run).to_string_lossy().into_owned()];
    let mut cmd = h.sandbox.confined(&Confined { plugin: Some(&m.dir), argv: &argv, access: m.access, data: Some(&data), show: &crate::mcp::own_node(), owner: true })?;
    cmd.envs(plugins::own_settings(&m.plugin)).env("PYTHONDONTWRITEBYTECODE", "1");
    let (mut from, to) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut err = vec![];
        let _ = from.by_ref().take(64 << 10).read_to_end(&mut err);
        let _ = tx.send(String::from_utf8_lossy(&err).into_owned());
        let _ = std::io::copy(&mut from, &mut std::io::sink());
    });
    request["version"] = VERSION.into();
    let wait = wait.min(m.timeout);
    let out = crate::shell::run_command_with(cmd, Some(request.to_string().into_bytes()), Some(to.into()), wait, cancel, |_| {})?;
    let err = rx.recv_timeout(Duration::from_secs(1)).unwrap_or_default();
    if out.cancelled {
        return Err("cancelled".into());
    }
    if out.timed_out {
        return Err(format!("it took longer than {}s", wait.as_secs_f32()));
    }
    if out.dropped > 0 {
        return Err("it printed too much".into());
    }
    if out.code != Some(0) {
        let how = out.code.map_or_else(|| "it was killed".to_string(), |c| format!("exit {c}"));
        let why = err.lines().rev().map(str::trim).find(|l| !l.is_empty()).map(|l| format!(": {}", clip(&one_line(l), 300))).unwrap_or_default();
        return Err(format!("{how}{why}"));
    }
    let text = out.text.trim();
    if text.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(text).map_err(|e| format!("what it printed isn't JSON ({e})"))
}

fn one_line(s: &str) -> String {
    s.chars().map(|c| if c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') { ' ' } else { c }).collect::<String>().trim().to_string()
}

// ───────────────────────────── how far each got ─────────────────────────────

#[derive(Clone, Default, Serialize, Deserialize)]
struct Progress {
    /// Messages up to this one were given, or never will be.
    #[serde(default)]
    cursor: i64,
    /// Messages after the cursor that were given.
    #[serde(default)]
    sent: Vec<i64>,
    /// How far into the log of what was forgotten it was told.
    #[serde(default)]
    forgotten: u64,
    /// Turns given so far.
    #[serde(default)]
    turns: u64,
    #[serde(default)]
    failures: u32,
    /// Not before then, after a failure.
    #[serde(default)]
    retry_at: u64,
    #[serde(default)]
    error: String,
}

type Book = BTreeMap<String, Progress>;

fn book_file(p: &Paths) -> std::path::PathBuf {
    p.home.join("memory-plugins.json")
}

fn read_book(p: &Paths) -> Book {
    std::fs::read(book_file(p)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write_book(p: &Paths, book: &Book) -> Result<(), String> {
    let data = serde_json::to_vec_pretty(book).map_err(|e| e.to_string())?;
    crate::paths::write_atomic(&book_file(p), &data).map_err(|e| format!("{}: {e}", book_file(p).display()))
}

/// One ezharness at a time brings them up to date. Held while it's open.
struct Held(#[allow(dead_code)] std::fs::File);

fn hold(p: &Paths, wait: bool) -> Option<Held> {
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).custom_flags(crate::os::O_NOFOLLOW).open(p.home.join("memory-plugins.lock")).ok()?;
    // Released when the file closes.
    let locked = if wait { file.lock().is_ok() } else { file.try_lock().is_ok() };
    locked.then_some(Held(file))
}

// ───────────────────────────── retain and forget ─────────────────────────────

/// Tell memory plugins what was forgotten, then give them what's new: all of
/// it, or some (a running ezharness, between turns). `retain` false: only what
/// was forgotten. Returns a line for each plugin.
pub fn sync(h: &Host, plugins: &[Plugin], all: bool, retain: bool, cancel: &AtomicBool) -> Vec<String> {
    let memories = memories(plugins);
    if memories.is_empty() {
        return vec![];
    }
    let Some(_held) = hold(h.paths, all) else { return vec![] };
    let mut book = read_book(h.paths);
    let mut lines = vec![];
    for m in memories {
        book.entry(m.plugin.clone()).or_insert_with(|| Progress { forgotten: share::forgotten_end(h.paths), ..Progress::default() });
        if !all && book[&m.plugin].retry_at > session::now() {
            continue;
        }
        let result = bring_up_to_date(h, m, &mut book, all, retain, cancel);
        let p = book.get_mut(&m.plugin).expect("added above");
        match result {
            Ok(given) => {
                (p.failures, p.retry_at) = (0, 0);
                p.error.clear();
                if retain {
                    lines.push(format!("memory plugin {}: gave it {given} turn(s)", m.plugin));
                }
            }
            Err(e) => {
                p.failures += 1;
                p.retry_at = session::now() + 30 * (1 << p.failures.min(7));
                p.error = clip(&one_line(&e), 300);
                lines.push(format!("memory plugin {}: {}", m.plugin, p.error));
            }
        }
        let _ = write_book(h.paths, &book);
    }
    lines
}

/// Tell it what was forgotten. A new archive comes first, before anything is
/// given from it. Messages forgotten come after: a message can be logged as
/// forgotten before that's saved, and be given meanwhile.
fn tell_forgotten(h: &Host, m: &Memory, book: &mut Book, messages: bool, cancel: &AtomicBool) -> Result<(), String> {
    let p = book.get_mut(&m.plugin).expect("added before");
    let (entries, end) = share::forgotten_since(h.paths, p.forgotten)?;
    let anew = entries.iter().any(|e| e["all"] == true);
    if entries.is_empty() || !anew && !messages {
        return Ok(());
    }
    let given = p.turns > 0 || p.cursor > 0 || !p.sent.is_empty();
    if anew {
        // The archive was replaced: what it has refers to another one.
        if given {
            call(h, m, json!({"op": "forget", "all": true}), m.timeout, cancel)?;
        }
        (p.cursor, p.turns) = (0, 0);
        p.sent.clear();
    } else if given {
        let references: BTreeSet<&str> = entries.iter().flat_map(|e| e["references"].as_array().into_iter().flatten().filter_map(Value::as_str)).collect();
        let references: Vec<&str> = references.into_iter().collect();
        for chunk in references.chunks(FORGET_PAGE) {
            call(h, m, json!({"op": "forget", "references": chunk}), m.timeout, cancel)?;
        }
    }
    p.forgotten = end;
    write_book(h.paths, book)
}

fn bring_up_to_date(h: &Host, m: &Memory, book: &mut Book, all: bool, retain: bool, cancel: &AtomicBool) -> Result<usize, String> {
    tell_forgotten(h, m, book, !retain, cancel)?;
    if !retain {
        return Ok(0);
    }
    let given = give(h, m, book, all, cancel)?;
    tell_forgotten(h, m, book, true, cancel)?;
    Ok(given)
}

/// The turns it hasn't had: all of them, or as many as a running ezharness
/// gives at a time.
fn give(h: &Host, m: &Memory, book: &mut Book, all: bool, cancel: &AtomicBool) -> Result<usize, String> {
    let mut given = 0;
    for _ in 0..if all { usize::MAX } else { PAGES_AT_ONCE } {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let p = &book[&m.plugin];
        let sent: HashSet<i64> = p.sent.iter().copied().collect();
        let (turns, cursor) = share::unsent(h.paths, p.cursor, &sent, PAGE)?;
        if !turns.is_empty() {
            call(h, m, json!({"op": "retain", "turns": turns.iter().map(turn_json).collect::<Vec<_>>()}), m.timeout, cancel)?;
        }
        let p = book.get_mut(&m.plugin).expect("added before");
        let moved = cursor != p.cursor;
        p.sent.extend(turns.iter().flat_map(|t| t.messages.iter().map(|m| m.id)));
        p.sent.retain(|id| *id > cursor);
        p.sent.sort_unstable();
        p.sent.dedup();
        p.cursor = cursor;
        p.turns += turns.len() as u64;
        given += turns.len();
        write_book(h.paths, book)?;
        if turns.is_empty() && !moved {
            break;
        }
    }
    Ok(given)
}

fn turn_json(t: &share::Turn) -> Value {
    let messages: Vec<Value> = t
        .messages
        .iter()
        .map(|m| json!({"reference": m.reference, "role": m.role, "text": clip(&m.text, MESSAGE), "at": (m.recorded > 0).then(|| session::fmt_utc(m.recorded))}))
        .collect();
    json!({"id": t.id, "project": t.project, "messages": messages})
}

/// This ezharness keeps running (the terminal UI, the gateway): it brings
/// memory plugins up to date, now and after each turn. Print mode leaves that
/// to them, because it would stop halfway.
pub fn keep_up(rt: &Arc<Runtime>, cfg: &AiConfig) {
    KEEPS_UP.store(true, Ordering::Relaxed);
    wake(rt, cfg);
}

static KEEPS_UP: AtomicBool = AtomicBool::new(false);

/// After a turn, and at startup: bring them up to date, out of the way.
pub fn wake(rt: &Arc<Runtime>, cfg: &AiConfig) {
    if !KEEPS_UP.load(Ordering::Relaxed) {
        return;
    }
    let plugins = rt.plugins.current();
    if memories(&plugins).is_empty() {
        return;
    }
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    /// Done, however it ends.
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            RUNNING.store(false, Ordering::Release);
        }
    }
    let (rt, run_commands, web) = (rt.clone(), cfg.run_commands, cfg.web);
    std::thread::spawn(move || {
        let _done = Done;
        let h = Host { paths: &rt.paths, sandbox: &rt.sandbox, run_commands, web };
        let _ = sync(&h, &plugins, false, true, &AtomicBool::new(false));
    });
}

// ───────────────────────────── recall ─────────────────────────────

/// A memory of a plugin, which may come up.
pub struct Note {
    pub text: String,
    pub references: Vec<String>,
    /// The date of the newest message it cites.
    pub at: u64,
}

pub struct Recalled {
    pub plugin: String,
    pub notes: Vec<Note>,
}

impl Recalled {
    /// As the agent sees it, after ezharness's own evidence.
    pub fn block(&self) -> String {
        let mut out = format!("Notes of the memory plugin {}, each with the messages it rests on:\n", self.plugin);
        for n in &self.notes {
            let when = if n.at == 0 { "unknown date".into() } else { session::fmt_datetime(n.at) };
            out.push_str(&format!("- {} [{}; {when}]\n", json!(n.text), n.references.join(", ")));
        }
        out
    }

    pub fn json(&self) -> Value {
        json!({"plugin": self.plugin, "memories": self.notes.iter().map(|n| json!({"text": n.text, "references": n.references, "at": n.at})).collect::<Vec<_>>()})
    }
}

/// The references at the start of the lines of ezharness's own evidence.
fn shown(evidence: &str) -> HashSet<String> {
    evidence
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let line = line.strip_prefix("claim ").and_then(|l| l.split_once(" · ")).map_or(line, |(_, rest)| rest);
            let first = line.split(' ').next()?;
            let (session, seq) = first.split_once('#')?;
            (!session.is_empty() && !seq.is_empty() && session.chars().chain(seq.chars()).all(|c| c.is_ascii_digit())).then(|| first.to_string())
        })
        .collect()
}

/// ezharness's own recall (`native`) and the plugins', side by side. Then what
/// of theirs may come up here and adds to it. Also what went wrong.
pub fn with_plugins(h: &Host, memories: &[&Memory], ctl: &Controls, query: &str, wait: Duration, cancel: &AtomicBool, native: impl FnOnce() -> String) -> (String, Vec<Recalled>, Vec<String>) {
    let project = store::active_project(h.paths, ctl).ok().flatten();
    let alias = lock(&ctl.session_id).clone();
    let (name, session) = share::here(h.paths, project, &alias).unwrap_or_default();
    let dates = store::recall_dates(query);
    let (each, room) = (8, 3000);
    let request = json!({
        "op": "recall",
        "query": clip(query, 4000),
        "limit": each,
        "project": name,
        "today": session::fmt_datetime(crate::prompt::today()).get(..10),
        "before": dates.1.map(|c| session::fmt_utc(c.max(0) as u64)),
    });
    let request = &request;
    let (evidence, answers) = std::thread::scope(|s| {
        let asked: Vec<_> = memories.iter().map(|&m| (m.plugin.clone(), s.spawn(move || call(h, m, request.clone(), wait, cancel)))).collect();
        let evidence = native();
        let answers: Vec<(String, Result<Value, String>)> = asked.into_iter().map(|(plugin, a)| (plugin, a.join().unwrap_or_else(|_| Err("something went wrong in ezharness".into())))).collect();
        (evidence, answers)
    });
    let (recalled, problems) = sift(h.paths, answers, project, dates, session, &shown(&evidence), each, room);
    (evidence, recalled, problems)
}

/// Of what plugins answered, what may come up here and isn't there already.
#[allow(clippy::too_many_arguments)]
fn sift(p: &Paths, answers: Vec<(String, Result<Value, String>)>, project: Option<i64>, dates: (Option<i64>, Option<i64>), session: Option<i64>, shown: &HashSet<String>, each: usize, room: usize) -> (Vec<Recalled>, Vec<String>) {
    let mut problems = vec![];
    let mut lists = vec![];
    for (plugin, answer) in answers {
        match answer {
            Ok(v) => match v["memories"].as_array() {
                Some(list) => lists.push((plugin, list.iter().take(50).cloned().collect::<Vec<_>>())),
                None => problems.push(format!("the memory plugin {plugin} answered without a list of `memories`")),
            },
            Err(e) => problems.push(format!("the memory plugin {plugin} didn't recall anything: {}", clip(&e, 300))),
        }
    }
    let cited = |item: &Value| -> Vec<String> { item["references"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|r| r.trim().to_string()).take(20).collect() };
    let all: Vec<String> = lists.iter().flat_map(|(_, list)| list.iter().flat_map(cited)).collect::<BTreeSet<_>>().into_iter().collect();
    let ok: HashMap<String, u64> = match share::citable(p, project, dates.1, &all) {
        Ok(mut ok) => {
            if let Some(from) = dates.0 {
                ok.retain(|_, at| *at as i64 >= from);
            }
            ok
        }
        Err(e) => {
            problems.push(format!("memory plugins: {e}"));
            return (vec![], problems);
        }
    };
    let here = session.map(|s| format!("{s}#"));
    let (mut said, mut used, mut out) = (HashSet::new(), 0, vec![]);
    for (plugin, list) in lists {
        let mut notes = vec![];
        for item in &list {
            let Some(text) = item["text"].as_str().map(one_line).filter(|t| !t.is_empty()) else { continue };
            let references = cited(item);
            // Every message it rests on must be one that may come up here.
            if references.is_empty() || references.iter().any(|r| !ok.contains_key(r)) {
                continue;
            }
            // Those are in front of the agent already.
            if references.iter().all(|r| shown.contains(r) || here.as_ref().is_some_and(|h| r.starts_with(h.as_str()))) {
                continue;
            }
            let key: String = text.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
            if !said.insert(key) {
                continue;
            }
            let text = clip(&text, NOTE);
            let size = text.len() + 24 * references.len() + 32;
            if notes.len() >= each || used + size > room {
                break;
            }
            used += size;
            let at = references.iter().filter_map(|r| ok.get(r)).max().copied().unwrap_or(0);
            notes.push(Note { text, references, at });
        }
        if !notes.is_empty() {
            out.push(Recalled { plugin, notes });
        }
    }
    (out, problems)
}

/// What comes up before the user's message: ezharness's own memory, and then
/// what memory plugins add to it. Only in the owner's own conversations.
pub fn recall(t: &Turn, typed: &str) -> String {
    let p = &t.rt.paths;
    let native = || store::recall(p, &t.ctl, typed).unwrap_or_default();
    let memories = memories(&t.plugins);
    if memories.is_empty() || *lock(&t.ctl.audience) != store::OWNER {
        return native();
    }
    let h = Host { paths: p, sandbox: &t.rt.sandbox, run_commands: t.cfg.run_commands, web: t.cfg.web };
    let (mut evidence, recalled, problems) = with_plugins(&h, &memories, &t.ctl, typed, RECALL_WAIT, &t.ctl.cancel, native);
    for problem in problems {
        tell(t, problem);
    }
    for r in recalled {
        if !evidence.is_empty() && !evidence.ends_with('\n') {
            evidence.push('\n');
        }
        evidence.push_str(&r.block());
    }
    evidence
}

/// Once for each kind of problem: its words without the numbers.
fn tell(t: &Turn, problem: String) {
    static TOLD: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let kind: String = problem.chars().filter(|c| !c.is_ascii_digit()).collect();
    if lock(TOLD.get_or_init(Mutex::default)).insert(kind) {
        let _ = t.tx.send(Ev::Warn(problem));
    }
}

// ───────────────────────────── for the owner ─────────────────────────────

/// For `memory status`: how far each memory plugin got.
pub fn status(p: &Paths, plugins: &[Plugin]) -> String {
    let book = read_book(p);
    let mut out = String::new();
    for m in memories(plugins) {
        let progress = book.get(&m.plugin).cloned().unwrap_or_default();
        let waiting = share::waiting(p, progress.cursor, &progress.sent.iter().copied().collect()).unwrap_or(0);
        out.push_str(&format!("\nMemory plugin {}: {} turn(s) given, about {waiting} waiting", m.plugin, progress.turns));
        if !progress.error.is_empty() {
            let again = if progress.retry_at > session::now() { format!("; tries again at {}", session::fmt_datetime(progress.retry_at)) } else { String::new() };
            out.push_str(&format!("\n  last problem: {}{again}", progress.error));
        }
    }
    out
}

/// `ezharness memory plugin NAME export | forget-all | start-over`.
pub fn cli(h: &Host, plugins: &[Plugin], args: &[String]) -> Result<String, String> {
    let usage = "usage: ezharness memory plugin NAME export | forget-all | start-over";
    let [name, what] = args else { return Err(usage.into()) };
    let m = memories(plugins).into_iter().find(|m| m.plugin == *name).ok_or_else(|| format!("no memory plugin {name:?} is on. `ezharness plugins list` shows them"))?;
    let never = AtomicBool::new(false);
    match what.as_str() {
        "export" => {
            let all = call(h, m, json!({"op": "export"}), m.timeout, &never)?;
            let list = all["memories"].as_array().ok_or("it answered without a list of `memories`")?;
            let references: Vec<String> = list.iter().flat_map(|i| i["references"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string)).collect::<BTreeSet<_>>().into_iter().collect();
            let ok = share::citable(h.paths, None, None, &references)?;
            let lines: Vec<String> = list
                .iter()
                .map(|i| {
                    let cited: Vec<&str> = i["references"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    let comes_up = !cited.is_empty() && cited.iter().all(|r| ok.contains_key(*r));
                    json!({"text": i["text"], "references": cited, "can_come_up": comes_up}).to_string()
                })
                .collect();
            Ok(lines.join("\n"))
        }
        "forget-all" | "start-over" => {
            let _held = hold(h.paths, true);
            call(h, m, json!({"op": "forget", "all": true}), m.timeout, &never)?;
            let mut book = read_book(h.paths);
            // forget-all: what was said before stays forgotten. start-over: it gets all of it again.
            let cursor = if what == "forget-all" { share::last_event(h.paths)? } else { 0 };
            book.insert(m.plugin.clone(), Progress { cursor, forgotten: share::forgotten_end(h.paths), ..Progress::default() });
            write_book(h.paths, &book)?;
            Ok(if what == "forget-all" {
                format!("{name} forgot everything. It gets your conversations from now on, unless you turn it off: ezharness plugins disable {name}")
            } else {
                format!("{name} forgot everything, and gets all your conversations again: from a running ezharness after its next turn, or now with ezharness memory drain")
            })
        }
        _ => Err(usage.into()),
    }
}

/// `ezharness memory …`, with memory plugins where they take part. `host`
/// loads the plugins and the sandbox, only for the commands that need them.
pub fn maintenance(paths: &Paths, args: &[String], chat_learning: bool, host: impl FnOnce() -> (Arc<Vec<Plugin>>, Sandbox, bool, bool)) -> Result<String, String> {
    let first = args.first().map(String::as_str).unwrap_or_default();
    match first {
        "plugin" => {
            let (plugins, sandbox, run_commands, web) = host();
            cli(&Host { paths, sandbox: &sandbox, run_commands, web }, &plugins, &args[1..])
        }
        "probe" if memories(&plugins::inspect_enabled(&paths.home, &paths.root).0).is_empty() => store::maintenance(paths, args, chat_learning),
        "probe" => {
            let (plugins, sandbox, run_commands, web) = host();
            let h = Host { paths, sandbox: &sandbox, run_commands, web };
            let memories = memories(&plugins);
            let never = AtomicBool::new(false);
            store::probe_with(paths, &|ctl: &Controls, query: &str, native: &dyn Fn() -> Result<String, String>| {
                if memories.is_empty() {
                    return native().map(|e| (e, None));
                }
                let mut failed = None;
                let (evidence, recalled, problems) = with_plugins(&h, &memories, ctl, query, Duration::from_secs(600), &never, || native().unwrap_or_else(|e| {
                    failed = Some(e);
                    String::new()
                }));
                if let Some(e) = failed {
                    return Err(e);
                }
                let mut with = evidence.clone();
                for r in &recalled {
                    with.push_str(&r.block());
                }
                Ok((evidence, Some(json!({"plugins": recalled.iter().map(Recalled::json).collect::<Vec<_>>(), "with_plugins": with, "plugin_problems": problems}))))
            })
        }
        "drain" | "forget" | "correct" | "delete-session" | "restore" => {
            let out = store::maintenance(paths, args, chat_learning);
            // Memory plugins don't need ezharness's own models to be brought up to date.
            if (out.is_err() && first != "drain") || memories(&plugins::inspect_enabled(&paths.home, &paths.root).0).is_empty() {
                return out;
            }
            let (plugins, sandbox, run_commands, web) = host();
            let lines = sync(&Host { paths, sandbox: &sandbox, run_commands, web }, &plugins, true, first == "drain", &AtomicBool::new(false));
            match out {
                Ok(out) => Ok(std::iter::once(out).chain(lines).collect::<Vec<_>>().join("\n")),
                Err(e) => Err(std::iter::once(e).chain(lines).collect::<Vec<_>>().join("\n")),
            }
        }
        "status" => {
            let out = store::maintenance(paths, args, chat_learning)?;
            // Only looks: nothing is staged or started.
            let (plugins, _) = plugins::inspect_enabled(&paths.home, &paths.root);
            Ok(out + &status(paths, &plugins))
        }
        _ => store::maintenance(paths, args, chat_learning),
    }
}

/// `!memory …` in chat and `/memory …` in the terminal: what's forgotten there
/// reaches memory plugins soon after, and status includes them.
pub fn command(rt: &Arc<Runtime>, cfg: &AiConfig, input: &str, dm: Option<&str>) -> Result<String, String> {
    let out = store::command(&rt.paths, input, dm, cfg.memory_learn)?;
    let what = input.split_whitespace().next().unwrap_or("status");
    let plugins = rt.plugins.current();
    match what {
        "status" => Ok(out + &status(&rt.paths, &plugins)),
        "forget" | "correct" => {
            wake(rt, cfg);
            Ok(out)
        }
        _ => Ok(out),
    }
}

#[cfg(test)]
pub mod tests;
