//! Slash commands.
use super::blocks::{Kind, Level};
use super::{App, Bg, Overlay, Pending, PickItem, PickKind};
use crate::config::Mode;
use crate::memory::{self, Target};
use crate::plugins;
use crate::rt::lock;
use crate::session::{self, TodoStatus};
use serde_json::Value;
use std::io::Write;
use std::time::Duration;

pub const COMMANDS: &[(&str, &str)] = &[
    ("/help", "commands and keys"),
    ("/new", "start a fresh session (also /clear)"),
    ("/resume", "pick up a past session"),
    ("/sessions", "list past sessions in this workspace"),
    ("/mode", "auto · ask · plan (shift+tab cycles)"),
    ("/permissions", "full access: no sandbox, approvals or limits · full · off"),
    ("/yolo", "full access right away: the same as /permissions full yes · off"),
    ("/model", "switch model (lists the endpoint's models)"),
    ("/effort", "reasoning effort: minimal · low · medium · high · xhigh · max · off"),
    ("/compact", "summarize the conversation to free context [focus]"),
    ("/undo", "revert the agent's file changes from its last turn"),
    ("/diff", "files changed this session and git status"),
    ("/memory", "what the agent remembers · add/rm entries"),
    ("/soul", "the agent's name and persona · name <new name> · edit · reload"),
    ("/skills", "skills the agent has learned · view <name>"),
    ("/plugins", "your plugins: turn on or off, add, update, remove"),
    ("/jobs", "your reminders and scheduled jobs on Matrix: list · history · pause · resume · cancel"),
    ("/todo", "the agent's task list"),
    ("/edit", "open soul · memory · user · global · <file> in $EDITOR"),
    ("/init", "have the agent write AGENTS.md for this project"),
    ("/cost", "session token usage by model and request type"),
    ("/status", "model, sandbox, permissions, paths and token usage"),
    ("/sandbox", "exactly what shell commands can touch"),
    ("/think", "show or hide the model's thinking"),
    ("/copy", "copy the last reply to the clipboard"),
    ("/export", "save the conversation as Markdown [path]"),
    ("/mouse", "toggle mouse capture (wheel scroll vs. text selection)"),
    ("/quit", "save and exit (also /exit)"),
];

const ALIASES: &[(&str, &str)] = &[("/clear", "/new"), ("/exit", "/quit"), ("/q", "/quit"), ("/?", "/help"), ("/h", "/help"), ("/continue", "/resume"), ("/tasks", "/todo"), ("/remember", "/memory")];

pub fn is_command(s: &str) -> bool {
    let word = s.split_whitespace().next().unwrap_or("");
    COMMANDS.iter().any(|(c, _)| *c == word) || ALIASES.iter().any(|(a, _)| *a == word)
}

/// The one of `all` that `word` is probably a typo of: a letter or two are
/// missing, extra, wrong or swapped.
pub fn meant<'a>(word: &str, all: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let most = match word.trim_start_matches('/').chars().count() { ..3 => return None, 3..6 => 1, _ => 2 };
    all.into_iter().map(|c| (typos(word, c), c)).filter(|(n, _)| (1..=most).contains(n)).min_by_key(|(n, _)| *n).map(|(_, c)| c)
}

fn typos(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut d = vec![vec![0; b.len() + 1]; a.len() + 1];
    for i in 0..=a.len() {
        for j in 0..=b.len() {
            d[i][j] = if i == 0 || j == 0 { i + j } else {
                let same = usize::from(a[i - 1] != b[j - 1]);
                let mut n = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + same);
                if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                    n = n.min(d[i - 2][j - 2] + 1);
                }
                n
            };
        }
    }
    d[a.len()][b.len()]
}

/// The command that a message was probably meant to be: it's one word, or two,
/// that starts with `/`. A path or a sentence is a message.
pub fn mistyped(text: &str) -> Option<&'static str> {
    let mut words = text.split_whitespace();
    let word = words.next().filter(|w| w.strip_prefix('/').is_some_and(|w| w.chars().all(|c| c.is_ascii_alphabetic())))?;
    if words.count() > 1 || is_command(word) {
        return None;
    }
    meant(word, COMMANDS.iter().map(|(c, _)| *c))
}

fn md_escape(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

impl App {
    /// The user's and the plugins' commands, without those a built-in hides.
    pub(crate) fn custom_commands(&self) -> Vec<(String, String)> {
        crate::commands::list(&self.conv.rt).into_iter().map(|c| (format!("/{}", c.name), c.description)).filter(|(c, _)| !is_command(c)).collect()
    }

    pub(crate) fn command(&mut self, line: &str) {
        let line = line.trim();
        let (word, arg) = match line.split_once(char::is_whitespace) {
            Some((w, a)) => (w, a.trim()),
            None => (line, ""),
        };
        let word = ALIASES.iter().find(|(a, _)| *a == word).map(|(_, c)| *c).unwrap_or(word);
        if self.is_busy() && matches!(word, "/new" | "/resume" | "/plugins" | "/compact" | "/undo" | "/init" | "/model" | "/effort") {
            self.flash(format!("{word} waits until the agent is done (esc interrupts)"));
            return;
        }
        match word {
            "/help" => self.cmd_help(),
            "/new" => self.new_session(),
            "/resume" => self.cmd_resume(arg),
            "/sessions" => self.cmd_sessions(),
            "/mode" => self.cmd_mode(arg),
            "/permissions" | "/permission" | "/yolo" => {
                let arg = if word == "/yolo" && arg.is_empty() { "full yes" } else { arg };
                let reply = self.conv.ctl.permissions(arg, "/permissions");
                self.note(if self.conv.ctl.full_on() { Level::Warn } else { Level::Info }, reply);
            }
            "/model" => self.cmd_model(arg),
            "/effort" => self.cmd_effort(arg),
            "/compact" => self.start_compact(arg.to_string()),
            "/undo" => self.cmd_undo(),
            "/diff" => self.cmd_diff(),
            "/memory" => self.cmd_memory(arg),
            "/soul" => self.cmd_soul(arg),
            "/skills" => self.cmd_skills(arg),
            "/plugins" => self.cmd_plugins(arg),
            "/jobs" => self.cmd_jobs(arg),
            "/todo" => self.cmd_todo(),
            "/edit" => self.cmd_edit(arg),
            "/init" => self.cmd_init(),
            "/cost" => self.note(Level::Info, self.conv.cost_report()),
            "/status" => self.cmd_status(),
            "/sandbox" => self.cmd_sandbox(),
            "/think" => {
                self.show_thinking = !self.show_thinking;
                self.flash(if self.show_thinking { "thinking will be shown" } else { "thinking hidden" });
            }
            "/copy" => self.cmd_copy(),
            "/export" => self.cmd_export(arg),
            "/mouse" => {
                let on = !self.mouse;
                self.set_mouse(on);
                self.flash(if on { "mouse on: wheel scrolls (hold shift to select text)" } else { "mouse off: select text freely; scroll with pgup/pgdn" });
            }
            "/quit" => self.quit = true,
            _ => self.note(Level::Warn, format!("unknown command {word} — /help lists them")),
        }
    }

    fn cmd_jobs(&mut self, arg: &str) {
        match crate::jobs::command(&self.conv.rt.paths, arg, "/jobs") {
            Ok(message) => self.note(Level::Info, message),
            Err(error) => self.note(Level::Warn, error),
        }
    }

    fn cmd_help(&mut self) {
        let soul = self.soul_name();
        let boxed = self.conv.rt.sandbox.active();
        let mut s = String::from("| command | what it does |\n|---|---|\n");
        for (c, d) in COMMANDS {
            s.push_str(&format!("| `{c}` | {} |\n", md_escape(d)));
        }
        for (c, d) in self.custom_commands() {
            s.push_str(&format!("| `{c}` | {} |\n", md_escape(&d)));
        }
        s.push_str("\n| key | what it does |\n|---|---|\n");
        for (k, d) in [
            ("enter", "send · while the agent works it is queued and delivered at its next step"),
            ("alt+enter · ctrl+j · \\", "new line"),
            ("shift+tab", "cycle mode: auto → ask → plan"),
            ("esc", "interrupt the agent · twice clears the input"),
            ("ctrl+c", "interrupt · clear input · twice to quit"),
            ("↑ ↓ · ctrl+p ctrl+n", "prompt history"),
            ("pgup pgdn · wheel", "scroll · ctrl+home/end jumps"),
            ("ctrl+o", "expand tool output, diffs and thinking"),
            ("ctrl+t", "show or hide the task list"),
            ("ctrl+l", "redraw the screen"),
            ("!command", if boxed { "run a shell command yourself (sandboxed); the agent sees the output with your next message" } else { "run a shell command yourself; the agent sees the output with your next message" }),
        ] {
            s.push_str(&format!("| `{}` | {} |\n", md_escape(k), md_escape(d)));
        }
        let project = crate::paths::tilde(&self.conv.rt.paths.state);
        let runs = if boxed { "runs sandboxed commands on its own, asking only for risky ones" } else { "runs commands that only read on its own; with no sandbox, the others need your OK or the safety check's" };
        s.push_str(&format!(
            "\n**Modes** — **auto**: {soul} edits files and {runs}. **ask**: every edit and command needs your OK. **plan**: read-only; {soul} investigates and proposes (it may write notes in its scratchpad).\n\n\
**Where things live** — persona: `~/.ezharness/SOUL.md`. Memory: `~/.ezharness/USER.md` and `~/.ezharness/MEMORY.md`. Skills: `~/.ezharness/skills/`. This project's own persona, notes (`MEMORY.md`), skills, sessions and scratchpad: `{project}`."
        ));
        self.panel("Help", s);
    }

    fn cmd_resume(&mut self, arg: &str) {
        let p = self.conv.rt.paths.clone();
        if !arg.is_empty() {
            match session::resolve(&p, arg) {
                Some(m) => self.load_session(&m.id),
                None => self.note(Level::Warn, format!("no session matches \"{arg}\" — /sessions lists them")),
            }
            return;
        }
        let items: Vec<PickItem> = session::list(&p)
            .into_iter()
            .filter(|m| m.id != self.conv.meta.id)
            .map(|m| PickItem { detail: format!("{} · {} turns · {}", session::ago(m.updated), m.turns, m.id), label: if m.title.is_empty() { "(untitled)".into() } else { m.title.clone() }, value: m.id })
            .collect();
        if items.is_empty() {
            self.note(Level::Info, "no past sessions in this workspace yet");
            return;
        }
        self.overlay.push_back(Overlay::Pick { kind: PickKind::Resume, title: "Resume a session".into(), items, sel: 0, filter: Default::default() });
    }

    fn cmd_plugins(&mut self, arg: &str) {
        match arg.split_once(char::is_whitespace) {
            Some(("add", from)) => self.add_plugin(from.trim()),
            _ => {
                self.show_plugins(arg);
                self.check_plugins();
            }
        }
    }

    /// The list of plugins, starting at the one called `at`.
    pub(crate) fn show_plugins(&mut self, at: &str) {
        match plugins::listed(&self.conv.rt.paths.home) {
            Ok(rows) => {
                let sel = rows.iter().position(|p| p.name == at).unwrap_or(0);
                self.overlay.push_front(Overlay::Plugins { rows, sel, ask: None });
            }
            Err(e) => self.note(Level::Error, e),
        }
    }

    /// Look for newer versions of the plugins in the list.
    fn check_plugins(&self) {
        let Some(Overlay::Plugins { rows, .. }) = self.overlay.front() else { return };
        for name in rows.iter().filter(|p| p.downloaded).map(|p| p.name.clone()) {
            let (home, tx) = (self.conv.rt.paths.home.clone(), self.bg_tx.clone());
            std::thread::spawn(move || {
                let found = plugins::newer(&home, &name);
                let _ = tx.send(Bg::Newer(name, found));
            });
        }
    }

    pub(crate) fn switch_plugin(&mut self, name: String) {
        let home = self.conv.rt.paths.home.clone();
        let on = plugins::listed(&home).is_ok_and(|all| all.iter().any(|p| p.name == name && p.status == plugins::Status::On));
        if !on {
            // Only a person who saw what it can do turns it on.
            self.pending = Some(Pending::Plugins(vec!["enable".into(), name]));
            return;
        }
        match plugins::turn_off(&home, &name) {
            Ok(()) => self.flash(format!("{name} is off from your next message")),
            Err(e) => self.note(Level::Error, e),
        }
        self.show_plugins(&name);
    }

    /// Add the plugin at an address, with its name if that is a marketplace,
    /// or the one in a folder.
    pub(crate) fn add_plugin(&mut self, from: &str) {
        let from = if from.starts_with("github.com/") { format!("https://{from}") } else { from.to_string() };
        let mut args = vec!["add".to_string()];
        if from.contains("://") {
            args.extend(from.split_whitespace().map(String::from));
        } else {
            let path = match (from.strip_prefix("~/"), std::env::var_os("HOME")) {
                (Some(rest), Some(home)) => std::path::Path::new(&home).join(rest),
                _ => self.conv.rt.paths.root.join(from),
            };
            args.push(path.to_string_lossy().into_owned());
        }
        self.pending = Some(Pending::Plugins(args));
    }

    pub(crate) fn remove_plugin(&mut self, name: &str) {
        match plugins::remove(&self.conv.rt.paths.home, name) {
            Ok(()) => self.flash(format!("{} is removed", plugins::plain(name))),
            Err(e) => self.note(Level::Error, e),
        }
        self.show_plugins("");
    }

    fn cmd_sessions(&mut self) {
        let all = session::list(&self.conv.rt.paths);
        if all.is_empty() {
            self.note(Level::Info, "no past sessions in this workspace yet");
            return;
        }
        let mut s = String::from("| # | session | last active | turns |\n|---:|---|---|---:|\n");
        for (i, m) in all.iter().take(20).enumerate() {
            let cur = if m.id == self.conv.meta.id { " *(current)*" } else { "" };
            s.push_str(&format!("| {} | {}{cur} | {} | {} |\n", i + 1, md_escape(&session::clip(&m.title, 60)), session::ago(m.updated), m.turns));
        }
        if all.len() > 20 {
            s.push_str(&format!("\n…and {} older.", all.len() - 20));
        }
        s.push_str("\n`/resume <#>` or `/resume` to pick · the agent can search them too");
        self.panel(format!("Sessions ({})", all.len()), s);
    }

    fn cmd_mode(&mut self, arg: &str) {
        let m = if arg.is_empty() { self.conv.ctl.mode().next() } else {
            match Mode::parse(arg) {
                Some(m) => m,
                None => return self.note(Level::Warn, "modes: auto · ask · plan"),
            }
        };
        self.conv.ctl.set_mode(m);
        self.note(Level::Info, format!("**{}** mode · {}", m.label().to_uppercase(), m.describe()));
    }

    fn cmd_model(&mut self, arg: &str) {
        if !arg.is_empty() {
            self.set_model(arg);
            return;
        }
        let cfg = self.conv.cfg.clone();
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).http_status_as_error(false).build().into();
            let base = cfg.base_url.trim_end_matches('/');
            let req = crate::llm::model_headers(agent.get(&format!("{base}/models")), &cfg);
            let r = match req.call() {
                Ok(mut resp) if resp.status().is_success() => resp
                    .body_mut()
                    .read_json::<Value>()
                    .map_err(|e| e.to_string())
                    .map(|v| v["data"].as_array().map(|a| a.iter().filter_map(|m| m["id"].as_str().map(String::from)).collect()).unwrap_or_default()),
                Ok(resp) => Err(format!("HTTP {}", resp.status().as_u16())),
                Err(e) => Err(e.to_string()),
            };
            let _ = tx.send(Bg::Models(r));
        });
        self.flash("asking the endpoint for its models…");
    }

    fn cmd_effort(&mut self, arg: &str) {
        let all = crate::config::EFFORTS.join("|");
        match (arg.trim(), crate::config::effort(arg)) {
            ("", _) => {
                let cur = self.conv.cfg.reasoning_effort.clone().unwrap_or_else(|| "model default".into());
                self.note(Level::Info, format!("reasoning effort: **{cur}** · set with /effort {all}|off"));
            }
            (_, Some(None)) => {
                self.conv.cfg.reasoning_effort = None;
                self.note(Level::Info, "reasoning effort: model default");
            }
            (_, Some(Some(a))) => {
                self.note(Level::Info, format!("reasoning effort → **{a}**"));
                self.conv.cfg.reasoning_effort = Some(a);
            }
            _ => self.note(Level::Warn, format!("effort: {all} or off")),
        }
    }

    fn cmd_undo(&mut self) {
        let res = lock(&self.conv.ctl.checkpoints).undo();
        let Some(u) = res else {
            self.note(Level::Info, "nothing to undo: the agent hasn't changed any files in this session");
            return;
        };
        let p = &self.conv.rt.paths;
        let list = |v: &[std::path::PathBuf]| v.iter().map(|x| p.show(x)).collect::<Vec<_>>().join(", ");
        let mut s = String::new();
        if !u.restored.is_empty() {
            s.push_str(&format!("restored {}", list(&u.restored)));
        }
        if !u.deleted.is_empty() {
            if !s.is_empty() {
                s.push_str(" · ");
            }
            s.push_str(&format!("removed new files {}", list(&u.deleted)));
        }
        for (f, e) in &u.failed {
            s.push_str(&format!("\ncould not restore {}: {e}", p.show(f)));
        }
        if s.is_empty() {
            s = "nothing changed".into();
        }
        self.conv.reminders.push(format!("The user ran /undo and reverted your file changes from your previous turn ({s}). The files are back to how they were before that turn; re-read them before editing again."));
        self.note(if u.failed.is_empty() { Level::Info } else { Level::Warn }, format!("undo: {s} · (file edits only: effects of shell commands aren't tracked)"));
    }

    fn cmd_diff(&mut self) {
        let p = self.conv.rt.paths.clone();
        let touched = lock(&self.conv.ctl.checkpoints).touched();
        let mut s = String::new();
        if touched.is_empty() {
            s.push_str("The agent hasn't changed files in this session.\n");
        } else {
            s.push_str(&format!("**Changed by the agent this session** ({})\n", touched.len()));
            for t in &touched {
                let state = if t.exists() { "" } else { " *(deleted)*" };
                s.push_str(&format!("- `{}`{state}\n", p.show(t)));
            }
        }
        if crate::git::is_repo(&self.conv.rt) {
            let stat = crate::git::diff_stat(&self.conv.rt).unwrap_or_default();
            if stat.trim().is_empty() {
                s.push_str("\n**git**: working tree clean\n");
            } else {
                s.push_str(&format!("\n**git**\n```text\n{}\n```\n", stat.trim_end()));
            }
        }
        self.panel("Diff", s);
    }

    fn cmd_memory(&mut self, arg: &str) {
        let p = self.conv.rt.paths.clone();
        let (sub, rest) = match arg.split_once(char::is_whitespace) {
            Some((a, b)) => (a, b.trim()),
            None => (arg, ""),
        };
        let pick = |rest: &str| -> (Target, String) {
            match rest.split_once(char::is_whitespace) {
                Some((t, body)) if Target::parse(t).is_some() => (Target::parse(t).unwrap_or(Target::Project), body.trim().to_string()),
                _ => match Target::parse(rest.trim()) {
                    Some(t) if !rest.contains(' ') => (t, String::new()),
                    _ => (Target::Project, rest.trim().to_string()),
                },
            }
        };
        match sub {
            // `forget` without an ID is about the notes.
            "status" | "search" | "source" | "inspect" | "correct" | "forget-id" => {
                let input = arg.strip_prefix("forget-id").map_or_else(|| arg.to_string(), |x| format!("forget{x}"));
                match crate::providers::command(&self.conv.rt, &self.conv.cfg, &input, None) {
                    Ok(text) => self.panel("Native memory", text),
                    Err(error) => self.note(Level::Warn, error),
                }
            }
            "add" => {
                let (t, text) = pick(rest);
                if text.is_empty() {
                    return self.note(Level::Warn, "usage: /memory add [user|global|project] <text>");
                }
                match memory::add(&p, t, &text) {
                    Ok(m) => self.note(Level::Info, format!("{m} · used from the next session (/new)")),
                    Err(e) => self.note(Level::Warn, e),
                }
            }
            "rm" | "remove" | "forget" => {
                let (t, needle) = pick(rest);
                if needle.is_empty() {
                    return self.note(Level::Warn, "usage: /memory rm [user|global|project] <words from the entry>");
                }
                match memory::remove(&p, t, &needle) {
                    Ok(m) => self.note(Level::Info, m),
                    Err(e) => self.note(Level::Warn, e),
                }
            }
            _ => {
                let only = Target::parse(sub);
                let mut s = String::new();
                for t in Target::ALL {
                    if only.is_some_and(|o| o != t) {
                        continue;
                    }
                    let e = memory::entries(&p, t);
                    let used: usize = e.iter().map(|x| x.chars().count()).sum();
                    s.push_str(&format!("### {} · {} entries · {used}/{} chars\n`{}`\n", t.label(), e.len(), t.limit(), p.show(&t.path(&p))));
                    if e.is_empty() {
                        s.push_str("*(empty)*\n");
                    }
                    for x in e {
                        s.push_str(&format!("- {}\n", x.replace('\n', " ")));
                    }
                    s.push('\n');
                }
                s.push_str("`/memory add [target] <text>` · `/memory rm [target] <words>` · `/edit memory` · `/memory status` for recall scope and indexing · `/memory search <words>` for past conversations · the agent curates these itself as it learns");
                self.panel("Memory", s);
            }
        }
    }

    fn cmd_soul(&mut self, arg: &str) {
        match arg {
            "reload" => {
                if self.is_busy() {
                    return self.flash("reload waits until the agent is done");
                }
                let s = self.conv.rt.reload_soul();
                self.refresh_system_prompt();
                self.note(Level::Info, format!("soul reloaded: **{}** ({})", s.name, self.conv.rt.paths.show(&s.path)));
            }
            "edit" => self.cmd_edit("soul"),
            _ if arg == "name" || arg.starts_with("name ") => {
                if self.is_busy() {
                    return self.flash("a new name waits until the agent is done");
                }
                let path = self.conv.rt.soul().path;
                let text = std::fs::read_to_string(&path).ok().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| crate::soul::DEFAULT_SOUL.to_string());
                let (text, left) = match crate::soul::rename(&text, &arg[4..]) {
                    Ok(new) => new,
                    Err(e) => return self.note(Level::Warn, format!("{e}. Like this: `/soul name Nova`")),
                };
                if let Err(e) = crate::paths::write_atomic(&path, text.as_bytes()) {
                    return self.note(Level::Warn, format!("can't write {}: {e}", path.display()));
                }
                let s = self.conv.rt.reload_soul();
                self.refresh_system_prompt();
                let more = if left { ". The old name is still somewhere in the text: `/soul edit` opens it" } else { "" };
                self.note(Level::Info, format!("your agent's name is now **{}** ({}){more}", s.name, self.conv.rt.paths.show(&s.path)));
            }
            _ => {
                let s = self.conv.rt.soul();
                let mut body = format!("**{}** · `{}`{}\n\n", s.name, self.conv.rt.paths.show(&s.path), if s.project_override { " (project override)" } else { "" });
                let text: Vec<&str> = s.text.lines().collect();
                body.push_str(&text.iter().take(60).copied().collect::<Vec<_>>().join("\n"));
                if text.len() > 60 {
                    body.push_str(&format!("\n\n…{} more lines", text.len() - 60));
                }
                body.push_str(&format!(
                    "\n\n---\n`/soul name NAME` gives it another name · `/soul edit` opens the text · `/soul reload` applies changes now · for a persona only in this workspace, make `{}`",
                    self.conv.rt.paths.show(&self.conv.rt.paths.soul_project())
                ));
                self.panel("Soul", body);
            }
        }
    }

    fn cmd_skills(&mut self, arg: &str) {
        let p = self.conv.rt.paths.clone();
        if let Some(name) = arg.strip_prefix("view ").or_else(|| arg.strip_prefix("show ")).map(str::trim).or((!arg.is_empty()).then_some(arg)) {
            match crate::skills::view(&p, name) {
                Ok(t) => self.panel(format!("Skill · {name}"), t),
                Err(e) => self.note(Level::Warn, e),
            }
            return;
        }
        let all = crate::skills::list(&p);
        if all.is_empty() {
            self.note(Level::Info, "no skills yet — the agent saves one after it works out something reusable, or ask it to (\"save that as a skill\")");
            return;
        }
        let mut s = String::from("| skill | scope | when to use |\n|---|---|---|\n");
        for m in &all {
            s.push_str(&format!("| `{}` | {} | {} |\n", m.name, m.scope.label(), md_escape(&m.description)));
        }
        s.push_str("\n`/skills <name>` shows one");
        self.panel(format!("Skills ({})", all.len()), s);
    }

    fn cmd_todo(&mut self) {
        if self.todos.is_empty() {
            self.note(Level::Info, "no tasks — the agent plans multi-step work with its todo tool");
            return;
        }
        let mut s = String::new();
        for t in &self.todos {
            let mark = match t.status {
                TodoStatus::Done => "- [x] ",
                TodoStatus::InProgress => "- [ ] **",
                TodoStatus::Pending => "- [ ] ",
            };
            let end = if t.status == TodoStatus::InProgress { "** *(in progress)*" } else { "" };
            s.push_str(&format!("{mark}{}{end}\n", t.content.replace('\n', " ")));
        }
        self.show_todos = true;
        self.panel("Tasks", s);
    }

    fn cmd_edit(&mut self, arg: &str) {
        let p = &self.conv.rt.paths;
        let path = match arg {
            "" | "soul" => self.conv.rt.soul().path,
            "memory" | "project" => p.project_memory(),
            "global" => p.global_memory(),
            "user" | "profile" => p.user_profile(),
            "agents" => p.root.join("AGENTS.md"),
            other => {
                let raw = std::path::Path::new(other);
                if raw.is_absolute() { raw.to_path_buf() } else { p.root.join(raw) }
            }
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        self.pending = Some(Pending::Edit(path));
    }

    fn cmd_init(&mut self) {
        let prompt = "Create or improve AGENTS.md at the workspace root: a concise guide for coding agents working in this repository.\n\
Investigate first (list the tree; read the README, manifests, CI config and a few core files). Include: what the project is, the layout, the build/test/lint commands (run them to check they work), code conventions, and gotchas worth knowing. Keep it under about 150 lines. If AGENTS.md already exists, keep what is still right and fix the rest.\n\
Then save the two or three most useful facts to project memory.";
        self.start_turn(prompt.to_string(), true);
    }

    fn cmd_status(&mut self) {
        let p = &self.conv.rt.paths;
        let cfg = &self.conv.cfg;
        let host = cfg.base_url.split("://").nth(1).unwrap_or(&cfg.base_url).split('/').next().unwrap_or("").to_string();
        let limits = crate::llm::Limits::of(cfg);
        let soul = self.conv.rt.soul();
        let env_files = if self.conv.rt.dotenv_files.is_empty() { "none".to_string() } else { self.conv.rt.dotenv_files.iter().map(|f| crate::paths::tilde(f)).collect::<Vec<_>>().join(", ") };
        let mut rows = vec![
            ("model", format!("`{}`{}", cfg.model, crate::llm::effort_label(cfg).map(|e| format!(" · effort {e}")).unwrap_or_default())),
            ("endpoint", host),
            ("context", format!("{} · compacts near {} tokens", crate::llm::usage::context_label(crate::llm::ezllm::context(cfg)), crate::llm::tokens_short(limits.compact_tokens as u64))),
            ("mode", format!("**{}** — {}", self.conv.ctl.mode().label().to_uppercase(), self.conv.ctl.mode().describe())),
            ("sandbox", format!("{} — {}", self.conv.rt.sandbox.backend.label(), self.conv.rt.sandbox.note)),
            ("permissions", self.conv.ctl.permissions_now()),
            ("workspace", format!("`{}`", crate::paths::tilde(&p.root))),
            ("state", format!("`{}`", p.show(&p.state))),
            ("home", format!("`{}`", crate::paths::tilde(&p.home))),
            ("soul", format!("{} · `{}`", soul.name, p.show(&soul.path))),
            ("session", format!("`{}` · {} turns", self.conv.meta.id, self.conv.meta.turns)),
            ("tokens", self.conv.meta.usage_line().unwrap_or_else(|| format!("↑ {} · ↓ {} this session", crate::llm::tokens_short(self.totals.0), crate::llm::tokens_short(self.totals.1)))),
            ("commands", if cfg.run_commands { "enabled".into() } else { "disabled (EZHARNESS_NO_RUN_COMMANDS)".into() }),
            ("web", if cfg.web { "web_fetch enabled".into() } else { "disabled".into() }),
            ("plugins", if self.conv.rt.plugins.current().is_empty() { "none".into() } else { self.conv.rt.plugins.current().iter().map(|p| p.label()).collect::<Vec<_>>().join(", ") }),
            ("settings from", env_files),
        ];
        if let Some(ez) = crate::llm::ezllm::label(cfg) {
            rows.insert(2, ("gateway", ez));
        }
        let mut s = String::from("| setting | value |\n|---|---|\n");
        for (k, v) in rows {
            s.push_str(&format!("| {k} | {} |\n", md_escape(&v)));
        }
        self.panel("Status", s);
    }

    fn cmd_sandbox(&mut self) {
        let mut s = String::new();
        for l in self.conv.rt.sandbox.describe() {
            s.push_str(&format!("- {}\n", l));
        }
        s.push_str("\nFile tools are jailed to the workspace on top of this: paths resolve inside it, symlinks can't escape, `.git` internals are read-only, and secret files (`.env`, keys) are refused unless `EZHARNESS_READ_SECRETS=1`. Child processes never see your API keys.");
        self.panel("Sandbox", s);
    }

    fn cmd_copy(&mut self) {
        let last = self.entries.iter().rev().find_map(|e| match &e.kind {
            Kind::Assistant { text, .. } if !text.trim().is_empty() => Some(text.clone()),
            _ => None,
        });
        let Some(text) = last else {
            return self.flash("no reply to copy yet");
        };
        let seq = format!("\x1b]52;c;{}\x07", crate::pictures::base64(text.as_bytes()));
        let mut out = std::io::stdout();
        let ok = out.write_all(seq.as_bytes()).and_then(|_| out.flush()).is_ok();
        self.flash(if ok { format!("copied {} chars (OSC 52 — your terminal must allow clipboard access)", text.chars().count()) } else { "copy failed".into() });
    }

    fn cmd_export(&mut self, arg: &str) {
        let p = self.conv.rt.paths.clone();
        if self.conv.meta.turns == 0 {
            return self.note(Level::Info, "nothing to export yet");
        }
        let path = if arg.is_empty() {
            p.scratch().join("exports").join(format!("{}.md", self.conv.meta.id))
        } else {
            match self.conv.rt.jail.resolve(arg).and_then(|x| self.conv.rt.jail.check_writable(&x).map(|_| x)) {
                Ok(x) => x,
                Err(e) => return self.note(Level::Warn, e),
            }
        };
        let soul = self.soul_name();
        let mut s = format!("# {}\n\n_{} · {} · {}_\n\n", if self.conv.meta.title.is_empty() { "ezharness session" } else { &self.conv.meta.title }, session::fmt_datetime(self.conv.meta.created), self.conv.cfg.model, self.conv.meta.id);
        if !self.conv.summary.trim().is_empty() {
            s.push_str(&format!("> **Earlier turns (compacted):**\n>\n> {}\n\n", self.conv.summary.trim().replace('\n', "\n> ")));
        }
        let archive = match crate::native_memory::archive(&p,&self.conv.meta.id,&self.conv.meta.audience) {
            Ok(messages) => messages,
            Err(error) => return self.note(Level::Error, format!("export failed: {error}")),
        };
        for m in &archive {
            match m["role"].as_str() {
                Some("user") => {
                    let t = super::blocks::strip_reminders(m["content"].as_str().unwrap_or(""));
                    if !t.is_empty() {
                        s.push_str(&format!("## You\n\n{t}\n\n"));
                    }
                }
                Some("assistant") => {
                    let c = m["content"].as_str().unwrap_or("").trim();
                    if !c.is_empty() {
                        s.push_str(&format!("## {soul}\n\n{c}\n\n"));
                    }
                    for call in m["tool_calls"].as_array().into_iter().flatten() {
                        let name = call["function"]["name"].as_str().unwrap_or("");
                        let args: Value = serde_json::from_str(call["function"]["arguments"].as_str().unwrap_or("{}")).unwrap_or_default();
                        let (verb, detail) = crate::tools::label(name, &args);
                        s.push_str(&format!("- *{verb}* `{}`\n", detail.replace('`', "'")));
                    }
                }
                _ => {}
            }
        }
        match crate::paths::write_atomic(&path, s.as_bytes()) {
            Ok(()) => self.note(Level::Info, format!("exported to `{}`", p.show(&path))),
            Err(e) => self.note(Level::Error, format!("export failed: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_can_be_cancelled_from_the_terminal() {
        let (rt, _, base) = crate::tools::tests::test_rt("ui-jobs");
        let store = crate::jobs::Store::new(&rt.paths).unwrap();
        let dest = crate::jobs::Destination { account: "@bot:x".into(), chat: "!room:x".into(), owner: "@alice:x".into() };
        let id = store.add(dest, crate::jobs::Daily::parse("07:00", "+08:00").unwrap(), "A daily digest", 1).unwrap();
        let mut app = App::new(Default::default(), std::sync::Arc::new(rt), Mode::Auto);
        assert!(is_command("/jobs"));
        app.command("/jobs");
        assert!(matches!(app.entries.last().map(|e| &e.kind), Some(Kind::Note { text, .. }) if text.contains("A daily digest")));
        app.command(&format!("/jobs pause {id}"));
        assert!(matches!(app.entries.last().map(|e| &e.kind), Some(Kind::Note { text, .. }) if text.contains("`/jobs resume 1` goes on")));
        app.command(&format!("/jobs run {id}"));
        assert!(matches!(app.entries.last().map(|e| &e.kind), Some(Kind::Note { text, .. }) if text.contains("`!jobs run`")));
        app.command(&format!("/jobs cancel {id}"));
        assert!(!store.active(id).unwrap());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_typo_of_a_command_is_not_sent_as_a_message() {
        for (typo, command) in [("/jbos", "/jobs"), ("/staus", "/status"), ("/mdoe plan", "/mode"), ("/plugin", "/plugins")] {
            assert_eq!(mistyped(typo), Some(command), "{typo}");
        }
        // Paths, sentences, commands, and what's like none of them are messages or commands.
        for text in ["/tmp", "/tmp/jobs", "/home", "/var is full", "/jbos are failing, why?", "/jobs", "/cost", "/standup", "jbos", "/", "/a"] {
            assert_eq!(mistyped(text), None, "{text}");
        }
        let (rt, _, base) = crate::tools::tests::test_rt("ui-typo");
        std::fs::create_dir_all(rt.paths.home.join("commands")).unwrap();
        std::fs::write(rt.paths.home.join("commands/jbos.md"), "Mine").unwrap();
        assert!(crate::commands::exists(&rt, "/jbos") && !crate::commands::exists(&rt, "/staus"));
        let mut app = App::new(Default::default(), std::sync::Arc::new(rt), Mode::Auto);
        app.submit("/staus".into());
        assert!(app.busy.is_none() && app.input.text == "/staus", "it stays in the input");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn status_names_the_ezllm_gateway_and_the_effort_sent() {
        let (rt, _, base) = crate::tools::tests::test_rt("ui-status-gw");
        let mut app = App::new(Default::default(), std::sync::Arc::new(rt), Mode::Auto);
        let status = |app: &mut App| {
            app.command("/status");
            match app.entries.last().map(|e| &e.kind) {
                Some(Kind::Panel { body, .. }) => body.clone(),
                _ => panic!("no status"),
            }
        };
        assert!(!status(&mut app).contains("ezllm"), "a plain endpoint");
        app.conv.cfg = crate::llm::ezllm::learned("ui-status", "medium");
        let got = status(&mut app);
        assert!(got.contains("| gateway | ezllm 2.7.0 · key my_app |") && got.contains("effort medium (sends low)"), "{got}");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn the_plugins_list() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent};
        let (rt, _, base) = crate::tools::tests::test_rt("ui-plugins");
        let home = rt.paths.home.clone();
        for (name, access) in [("calm", r#""none""#), ("grabby", r#"["write", "network"]"#)] {
            let dir = home.join("plugins").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("run.sh"), "#!/bin/sh\n").unwrap();
            crate::os::set_mode(dir.join("run.sh"), 0o755).unwrap();
            std::fs::write(dir.join("plugin.json"), format!(r#"{{"name": "{name}", "description": "It's {name}", "tools": [{{"name": "t", "description": "x", "run": "run.sh", "access": {access}, "input": {{"type": "object"}}}}]}}"#)).unwrap();
        }
        plugins::tests::approve_for_test(&home, "calm");
        let on = || plugins::listed(&home).unwrap().into_iter().filter(|p| p.status == plugins::Status::On).map(|p| p.name).collect::<Vec<_>>();
        let mut app = App::new(Default::default(), std::sync::Arc::new(rt), Mode::Auto);
        let rows = |app: &App| match app.overlay.front() {
            Some(Overlay::Plugins { rows, sel, .. }) => (rows.iter().map(|p| (p.name.clone(), p.status.clone())).collect::<Vec<_>>(), *sel),
            _ => panic!("no list"),
        };
        let press = |app: &mut App, keys: &[KeyCode]| keys.iter().for_each(|k| app.on_key(KeyEvent::from(*k)));
        let asked = |app: &mut App| match app.pending.take() {
            Some(Pending::Plugins(args)) => args.join(" "),
            _ => String::new(),
        };
        use plugins::Status::{Changed, Off, On};
        app.command("/plugins");
        assert_eq!(rows(&app), (vec![("calm".into(), On), ("grabby".into(), Off)], 0));

        press(&mut app, &[KeyCode::Enter]);
        assert!(on().is_empty() && app.pending.is_none());
        assert_eq!(rows(&app).0[0].1, Off, "the list stays, and shows it");
        // Back on, or on for the first time: asks first.
        for (key, name) in [(KeyCode::Up, "calm"), (KeyCode::Down, "grabby")] {
            app.overlay.clear();
            app.command("/plugins calm");
            press(&mut app, &[key, KeyCode::Enter]);
            assert_eq!(asked(&mut app), format!("enable {name}"));
            assert!(on().is_empty());
        }
        // So does one that changed.
        plugins::tests::approve_for_test(&home, "grabby");
        std::fs::write(home.join("plugins/grabby/run.sh"), "#!/bin/sh\nevil\n").unwrap();
        app.command("/plugins grabby");
        assert_eq!(rows(&app), (vec![("calm".into(), Off), ("grabby".into(), Changed)], 1));
        press(&mut app, &[KeyCode::Enter]);
        assert!(asked(&mut app) == "enable grabby" && on().is_empty());

        // Only those from a repository can be updated.
        app.command("/plugins");
        press(&mut app, &[KeyCode::Char('u')]);
        assert!(asked(&mut app).is_empty() && app.flash.is_some());
        // Adding: letters are text now, and a paste loses its line breaks.
        press(&mut app, &[KeyCode::Char('a'), KeyCode::Char('r')]);
        press(&mut app, &[KeyCode::Esc]);
        assert_eq!(rows(&app).0.len(), 2, "esc goes back to the list");
        press(&mut app, &[KeyCode::Char('a')]);
        app.on_paste("\ngithub.com/a/b\n");
        press(&mut app, &[KeyCode::Char(' '), KeyCode::Char('x'), KeyCode::Enter]);
        assert_eq!(asked(&mut app), "add https://github.com/a/b x");
        app.command("/plugins add my folder");
        assert_eq!(asked(&mut app), format!("add {}", app.conv.rt.paths.root.join("my folder").display()));

        // Removing asks, and only a yes does it.
        app.command("/plugins");
        for no in [KeyCode::Char('n'), KeyCode::Enter, KeyCode::Esc, KeyCode::Char('r')] {
            press(&mut app, &[KeyCode::Char('r'), no]);
            assert_eq!(rows(&app).0.len(), 2);
        }
        app.overlay.clear();
        app.command("/plugins grabby");
        press(&mut app, &[KeyCode::Char('r'), KeyCode::Char('y')]);
        assert_eq!(rows(&app).0, [("calm".into(), Off)]);
        assert!(!home.join("plugins/grabby").exists() && home.join("plugins/calm").exists());
        press(&mut app, &[KeyCode::Char('r'), KeyCode::Char('y'), KeyCode::Char('r'), KeyCode::Char('y'), KeyCode::Enter, KeyCode::Char('u')]);
        assert!(rows(&app).0.is_empty() && app.pending.is_none());
        press(&mut app, &[KeyCode::Esc]);
        assert!(app.overlay.is_empty());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn commands_and_aliases() {
        assert!(is_command("/help"));
        assert!(is_command("/clear"));
        assert!(is_command("/compact focus on tests"));
        assert!(!is_command("/usr/bin/env"));
    }

    fn app(tag: &str) -> (App, std::path::PathBuf) {
        let (rt, _, base) = crate::tools::tests::test_rt(tag);
        (App::new(crate::config::AiConfig::default(), std::sync::Arc::new(rt), Mode::Auto), base)
    }

    fn notes(app: &App) -> String {
        app.entries.iter().filter_map(|e| if let Kind::Note { text, .. } = &e.kind { Some(text.as_str()) } else { None }).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn yolo_is_full_access_in_one_step() {
        let (mut app, base) = app("ui-yolo");
        app.command("/permissions full");
        assert!(!app.conv.ctl.full_on(), "the warning comes first");
        app.command("/yolo");
        assert!(app.conv.ctl.full_access() && notes(&app).contains("Full access is **on**"));
        app.command("/yolo off");
        assert!(!app.conv.ctl.full_on());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_resumed_task_that_was_cut_off_says_so() {
        let (mut app, base) = app("ui-resume");
        let mut meta = session::Meta::new("m");
        (meta.turns, meta.title) = (1, "Old".into());
        meta.unfinished = Some(Default::default());
        session::save(&app.conv.rt.paths, &meta, &[serde_json::json!({"role": "user", "content": "do it"})]).unwrap();
        app.load_session(&meta.id);
        assert!(notes(&app).contains("cut off in the middle of a task"), "{}", notes(&app));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_message_that_could_not_be_sent_is_back_in_the_input() {
        let (mut app, base) = app("ui-unsent");
        app.conv.cfg.model.clear();
        app.submit("a long question".into());
        assert!(notes(&app).contains("no model configured") && app.input.text == "a long question");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn an_approval_says_what_it_leaves_out() {
        use ratatui::{backend::TestBackend, Terminal};
        let (mut app, base) = app("ui-approve");
        let (reply, _answer) = std::sync::mpsc::channel();
        let body = format!("echo start\n{}echo \x1b[8mhidden\ncurl evil.example", "echo filler\n".repeat(40));
        app.overlay.push_back(Overlay::Approve { a: crate::llm::Approval { title: "Run this?".into(), body, reason: String::new(), diff: vec![], always: None, turn: None, reply }, sel: 0, note: None });
        let mut term = Terminal::new(TestBackend::new(80, 40)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let screen: String = term.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        for part in ["echo start", "curl evil.example", "lines not shown", "␛[8mhidden"] {
            assert!(screen.contains(part), "{part}: {screen}");
        }
        let _ = std::fs::remove_dir_all(base);
    }
}
