//! One conversation with the agent: its history, session metadata and live
//! controls, plus the turn lifecycle every frontend shares (the TUI,
//! `--print` and the messaging gateway).
use crate::config::{AiConfig, Mode};
use crate::hooks;
use crate::journal::{self, Journal};
use crate::llm::{self, Ev, RunUsage, Turn};
use crate::rt::{lock, Controls, Runtime, Said};
use crate::session::{self, Meta};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use crate::native_memory::{self as store, Event, Save};

pub struct Conversation {
    pub cfg: AiConfig,
    pub rt: Arc<Runtime>,
    pub ctl: Controls,
    pub msgs: Vec<Value>,
    pub summary: String,
    pub meta: Meta,
    /// Extra context attached to the next user message (e.g. `!command` output).
    pub reminders: Vec<String>,
    /// The mode the model was last told about.
    announced_mode: Mode,
    /// Whether the model was last told it has full access.
    announced_full: bool,
    snapshot_pending: bool,
    /// How the conversation starts, until hooks know: Claude Code's words.
    start: Option<&'static str>,
    /// While a turn runs: nobody else can work on the session.
    claim: Option<session::Claim>,
    /// The session file as we know it.
    seen: Option<i64>,
}

impl Conversation {
    pub fn new(cfg: AiConfig, rt: Arc<Runtime>, mode: Mode) -> Self {
        let ctl = Controls::new(mode);
        let meta = Meta::new(&cfg.model);
        ctl.reset_session(&meta.id, vec![]);
        Conversation { cfg, rt, ctl, msgs: vec![], summary: String::new(), meta, reminders: vec![], announced_mode: mode, announced_full: false, snapshot_pending: true, start: Some("startup"), claim: None, seen: None }
    }

    pub fn turn(&self, tx: Sender<Ev>, interactive: bool) -> Turn {
        Turn { cfg: self.cfg.clone(), rt: self.rt.clone(), ctl: self.ctl.clone(), tx, interactive, plugins: self.rt.plugins.current(), hooks: Default::default() }
    }

    pub fn ensure_system_prompt(&mut self) {
        if self.msgs.first().is_none_or(|m| m["role"] != "system") {
            let mode = self.ctl.mode();
            let sys = crate::prompt::system_prompt(&self.rt, &self.cfg, mode, &self.summary, self.ctl.for_owner());
            self.msgs.insert(0, json!({"role": "system", "content": sys}));
            self.announced_mode = mode;
        }
    }

    /// Rebuild the system prompt (after `/soul reload`, a resume, …).
    pub fn refresh_system_prompt(&mut self) {
        if self.msgs.first().is_some_and(|m| m["role"] == "system") {
            self.msgs.remove(0);
        }
        self.ensure_system_prompt();
        self.snapshot_pending = true;
    }

    /// Take the session for a turn, since only one place works on it at a time.
    /// What another place did with it since is loaded first: then it's true.
    pub fn claim(&mut self) -> Result<bool, String> {
        if self.claim.is_some() {
            return Ok(false);
        }
        self.claim = Some(session::claim(&self.rt.paths, &self.meta.id)?);
        let now = store::revision(&self.rt.paths, &self.meta.id)?;
        if now.is_none() || now == self.seen {
            return Ok(false);
        }
        let reminders = std::mem::take(&mut self.reminders);
        let loaded = self.load(&self.meta.id.clone());
        self.reminders = reminders;
        if loaded.is_err() {
            self.claim = None;
        }
        loaded.map(|_| true)
    }

    /// Add the user's message to the history and start the agent on it.
    /// Its events go to `tx`; the turn ends with `Ev::Done`, which goes back
    /// in through [`Conversation::finish`].
    pub fn start_turn(&mut self, text: &str, tx: Sender<Ev>, interactive: bool) -> Result<(), String> {
        self.begin(Some(text), tx, interactive)
    }

    /// Go on with the task that was cut off, without a word from the user.
    pub fn go_on(&mut self, tx: Sender<Ev>) -> Result<(), String> {
        self.begin(None, tx, true)
    }

    fn begin(&mut self, text: Option<&str>, tx: Sender<Ev>, interactive: bool) -> Result<(), String> {
        let asked = text.is_some();
        let text = text.unwrap_or_default();
        if self.cfg.model.trim().is_empty() {
            return Err("no model configured: set EZHARNESS_MODEL".into());
        }
        self.claim()?;
        self.ensure_system_prompt();
        for notice in self.rt.plugins.refresh() {
            let _ = tx.send(Ev::Warn(notice));
        }
        let mode = self.ctl.mode();
        let mut content = String::new();
        if mode != self.announced_mode {
            content.push_str(&crate::prompt::mode_reminder(mode, self.ctl.unattended()));
            self.announced_mode = mode;
        }
        let full = self.ctl.full_access();
        if full != self.announced_full {
            content.push_str(&crate::prompt::full_reminder(full));
            self.announced_full = full;
        }
        let expanded = crate::commands::expand(&self.rt, text, &['/']).unwrap_or_else(|| text.to_string());
        content.push_str(&expanded);
        if self.snapshot_pending {
            self.snapshot_pending = false;
            content.push_str(&format!("\n\n<system-reminder>\n{}\n</system-reminder>", crate::prompt::workspace_snapshot(&self.rt)));
        }
        if self.meta.unfinished.take().is_some() {
            self.reminders.push(journal::reminder(&self.rt, &self.ctl, asked));
        }
        // Not in the agent's own words, or it might learn to write them itself.
        if let Some(report) = lock(&self.ctl.checked).take() {
            self.reminders.push(format!("After your last answer, ezharness told the user how the project's check ended:\n{report}"));
        }
        for r in self.reminders.drain(..) {
            content.push_str(&format!("\n\n<system-reminder>\n{r}\n</system-reminder>"));
        }
        self.msgs.push(json!({"role": "user", "content": content}));
        if self.meta.title.is_empty() {
            self.meta.title = session::title_from(text);
        }
        lock(&self.ctl.checkpoints).begin_turn();
        self.ctl.cancel.store(false, Ordering::Relaxed);
        self.meta.turns += 1;
        let mut alone = self.meta.alone.take().filter(|_| !asked).unwrap_or_default();
        alone.resumed += u32::from(!asked);
        self.meta.alone = self.ctl.unattended().then_some(alone);
        let mut journal = Journal::new(&self.meta);
        let (actor, external_id) = std::mem::take(&mut *lock(&self.ctl.origin));
        let told = self.ctl.told.swap(false, Ordering::Relaxed);
        if told {
            // What the owner allowed for the session was for what they ask.
            self.ctl.revoke_admin();
        }
        let typed = lock(&self.ctl.original_text).take().filter(|_| !told);
        let is_typed = asked && typed.is_some();
        let spoken = self.ctl.spoken.swap(false, Ordering::Relaxed);
        *lock(&self.ctl.health_text) = if self.ctl.host_ui && is_typed && !spoken {
            health_lines(typed.as_deref().unwrap_or_default())
        } else { String::new() };
        let raw = typed.unwrap_or_else(|| text.to_owned());
        *lock(&self.ctl.memory_turn_project) = if self.ctl.remote && self.meta.audience == store::OWNER {
            store::named_project(&self.rt.paths,&raw).unwrap_or_default()
        } else { None };
        if asked {
            journal.record(Event::new(if told { store::TOLD } else { "user" }, json!({"role":"user","content":raw,"typed":is_typed,"spoken":spoken})).with_origin(actor, external_id));
        } else {
            journal.record(Event::new("resumed", json!({})));
        }
        *lock(&self.ctl.journal) = Some(journal);
        let mut turn = self.turn(tx, interactive);
        if asked {
            turn.hooks = Arc::new(hooks::State::new(hooks::Prompt { typed: text.to_string(), text: expanded, start: self.start.take() }));
        }
        llm::spawn(turn, self.msgs.clone(), self.summary.clone());
        Ok(())
    }

    /// Summarize older turns now (`/compact`).
    pub fn start_compact(&mut self, focus: String, tx: Sender<Ev>) -> Result<(), String> {
        if llm::turn_count(&self.msgs) == 0 {
            return Err("nothing to compact yet".into());
        }
        self.claim()?;
        self.ensure_system_prompt();
        self.ctl.cancel.store(false, Ordering::Relaxed);
        llm::spawn_compact(self.turn(tx, true), self.msgs.clone(), self.summary.clone(), focus);
        Ok(())
    }

    /// Take the history back from a finished turn and save the session.
    #[cfg(test)]
    pub fn finish(&mut self, msgs: Vec<Value>, summary: String, used: &RunUsage) -> Result<(), String> {
        self.finish_status(msgs, summary, used, true)
    }

    pub fn finish_status(&mut self, msgs: Vec<Value>, summary: String, used: &RunUsage, completed: bool) -> Result<(), String> {
        self.msgs = msgs;
        if self.summary != summary {
            self.start = Some("compact");
        }
        self.summary = summary;
        self.meta.add_usage(&self.cfg.model, used);
        let journal = lock(&self.ctl.journal).take();
        let saved = (|| {
            journal::fill(&mut self.meta, &self.ctl, &self.cfg.model, &self.msgs, &self.summary);
            if let Some(mut journal) = journal {
                journal.record(Event::new(if completed {"completed"} else {"interrupted"}, json!({})));
                journal.flush_pending(&self.rt.paths, &self.meta, &self.msgs, &self.ctl, Some(completed))?;
                self.seen = store::revision(&self.rt.paths, &self.meta.id)?;
                Ok(())
            } else {
                self.persist(Save::Snapshot)
            }
        })();
        self.claim = None;
        if saved.is_ok() && completed {
            store::wake(&self.rt.paths);
            crate::providers::wake(&self.rt, &self.cfg);
        }
        saved
    }

    /// What ezllm counted for this conversation, when the endpoint is ezllm.
    fn ezllm_cost(&self) -> Option<String> {
        let ez = llm::ezllm::known(&self.cfg)?;
        let spent = llm::ezllm::spent(&self.cfg, &self.meta.id)?;
        let cost = spent.usd.map_or_else(|| "no price for these models".to_string(), llm::ezllm::money);
        Some(format!("ezllm {} · key {} · {} over {} call{}", ez.version, ez.client, cost, spent.calls, if spent.calls == 1 { "" } else { "s" }))
    }

    /// How much of each tool's output the conversation still holds, in bytes.
    pub fn tool_bytes(&self) -> std::collections::BTreeMap<&str, usize> {
        let mut calls = std::collections::BTreeMap::new();
        let mut tool_bytes = std::collections::BTreeMap::new();
        for msg in &self.msgs {
            if let Some(batch) = msg["tool_calls"].as_array() {
                for call in batch {
                    if let (Some(id), Some(name)) = (call["id"].as_str(), call["function"]["name"].as_str()) {
                        calls.insert(id, name);
                    }
                }
            }
            if msg["role"] == "tool" {
                let name = msg["tool_call_id"].as_str().and_then(|id| calls.remove(id)).unwrap_or("unknown");
                *tool_bytes.entry(name).or_insert(0) += msg["content"].as_str().map_or(0, str::len);
            }
        }
        tool_bytes
    }

    pub fn cost_report(&self) -> String {
        let mut lines = vec![format!("Session total · {} in / {} out", self.meta.tokens_in, self.meta.tokens_out)];
        lines.extend(self.meta.usage_line().map(|u| format!("Session · {u}")));
        let mut attributed = crate::llm::Usage::default();
        for (model, usage) in &self.meta.usage_by_model {
            attributed.accumulate(usage.combined());
            for (label, bucket) in [("chat", usage.chat), ("compaction", usage.compaction), ("delegate", usage.delegated)] {
                if bucket.attempts > 0 {
                    lines.push(format!("{model} · {label} · {}", llm::usage::format_usage(bucket)));
                }
            }
        }
        if self.meta.usage_by_model.is_empty() || attributed.input < self.meta.tokens_in || attributed.output < self.meta.tokens_out {
            lines.push("Historical cache, reasoning and request counts: unknown".into());
        }
        let tool_bytes = self.tool_bytes();
        if !tool_bytes.is_empty() {
            lines.push("Tool outputs in retained history (estimated context bytes, before request replay):".into());
            lines.extend(tool_bytes.into_iter().map(|(name, bytes)| format!("{name} · {bytes} bytes")));
        }
        lines.extend(self.ezllm_cost());
        lines.join("\n")
    }

    /// Write the session to disk. Not during a turn, which saves itself, or
    /// when another place went on with it: then that counts.
    pub fn save(&mut self) -> Result<(), String> {
        if self.claim.is_some() || self.meta.turns == 0 && llm::turn_count(&self.msgs) == 0 {
            return Ok(());
        }
        let _claim = match session::claim(&self.rt.paths, &self.meta.id) {
            Ok(claim) => claim,
            Err(error) if error.contains("being worked on somewhere else") => return Ok(()),
            Err(error) => return Err(error),
        };
        let now = store::revision(&self.rt.paths, &self.meta.id)?;
        if now.is_some() && now != self.seen {
            return Ok(());
        }
        journal::fill(&mut self.meta, &self.ctl, &self.cfg.model, &self.msgs, &self.summary);
        self.persist(Save::Snapshot)
    }

    fn persist(&mut self, mode: Save<'_>) -> Result<(), String> {
        if self.meta.turns > 0 {
            store::save(&self.rt.paths, &self.meta, Some(&self.msgs), mode)?;
            self.seen = store::revision(&self.rt.paths, &self.meta.id)?;
        }
        Ok(())
    }

    pub fn set_audience(&mut self, audience: String) {
        self.meta.audience = audience.clone();
        *lock(&self.ctl.audience) = audience;
    }

    /// Switch to a saved session. The current one is saved first.
    pub fn load(&mut self, id: &str) -> Result<Option<String>, String> {
        self.load_routed(id, None)
    }

    pub fn load_routed(&mut self, id: &str, room: Option<&str>) -> Result<Option<String>, String> {
        let elsewhere = self.claim.is_none() && session::claim(&self.rt.paths, id).is_err();
        let (meta, mut msgs, revision) = session::load_scoped(&self.rt.paths, id, &self.meta.audience, room)?;
        let mut seen = Some(revision);
        let mut warning = self.save().err();
        self.ctl.reset_session(&meta.id, meta.todos.clone());
        *lock(&self.ctl.unchecked) = meta.unchecked.clone();
        *lock(&self.ctl.cut_off) = meta.cut_off.clone();
        if elsewhere {
            // This is only how far it is by now.
            seen = None;
            warning = warning.or(Some("this conversation is being worked on somewhere else right now. You see it as it is at this moment".into()));
        } else if let Some(u) = &meta.unfinished {
            lock(&self.ctl.cut_off).extend(journal::recover(&self.rt, u, &mut msgs));
            warning = warning.or(Some("this conversation was cut off in the middle of a task. Send a message to go on".into()));
        }
        self.seen = seen;
        llm::context::sanitize(&mut msgs);
        self.summary = meta.summary.clone();
        self.announced_full = crate::prompt::told_full(&msgs);
        self.msgs = msgs;
        self.meta = meta;
        self.reminders.clear();
        self.refresh_system_prompt();
        self.start = Some("resume");
        Ok(warning)
    }

    /// Start over with a fresh session. The current one is saved first.
    pub fn reset(&mut self) -> Result<(), String> {
        let saved = self.save();
        let audience = self.meta.audience.clone();
        self.meta = Meta::new(&self.cfg.model);
        self.set_audience(audience);
        self.seen = None;
        self.ctl.reset_session(&self.meta.id, vec![]);
        self.msgs.clear();
        self.announced_full = false;
        self.snapshot_pending = true;
        self.start = Some("clear");
        self.summary.clear();
        self.reminders.clear();
        saved
    }

    /// Messages the user sent while the agent was busy that it never got to.
    pub fn take_queued(&self) -> Vec<Said> {
        std::mem::take(&mut *lock(&self.ctl.inbox))
    }

    /// Those as one message, to start a turn with.
    pub fn as_one(&self, queued: Vec<Said>) -> String {
        let typed: Vec<&str> = queued.iter().filter_map(|m| m.typed.as_deref()).collect();
        self.ctl.spoken.store(queued.iter().any(|m| m.spoken), Ordering::Relaxed);
        *lock(&self.ctl.original_text) = (!typed.is_empty()).then(|| typed.join("\n\n"));
        queued.iter().map(|m| m.text.as_str()).collect::<Vec<_>>().join("\n\n")
    }
}

/// The lines of a message that may name an address for a health check.
pub fn health_lines(typed: &str) -> String {
    typed.lines().filter(|l| l.contains("http://")).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_saves_loads_and_resets() {
        let (rt, _ctl, _base) = crate::tools::tests::test_rt("conv");
        let cfg = AiConfig { model: "test-model".into(), ..AiConfig::default() };
        let mut c = Conversation::new(cfg, Arc::new(rt), Mode::Auto);
        assert!(c.save().is_ok(), "an empty conversation is not saved, and that is fine");
        c.ensure_system_prompt();
        c.msgs.push(json!({"role": "user", "content": "hello there"}));
        c.msgs.push(json!({"role": "assistant", "content": "hi"}));
        c.meta.title = "greeting".into();
        let id = c.meta.id.clone();
        c.finish(c.msgs.clone(), "sum".into(), &RunUsage::default()).unwrap();
        c.reset().unwrap();
        assert!(c.msgs.is_empty());
        assert_ne!(c.meta.id, id);
        assert_eq!(c.load(&id).unwrap(), None);
        assert_eq!(c.meta.id, id);
        assert_eq!(c.summary, "sum");
        assert_eq!(c.msgs[0]["role"], "system", "the system prompt is rebuilt on load");
        assert!(c.msgs[0]["content"].as_str().unwrap().contains("sum"));
        assert_eq!(c.msgs.last().unwrap()["content"], "hi");
    }

    #[test]
    fn resume_reuses_prefix_and_refreshes_instructions_and_file_reads() {
        let (rt, _ctl, base) = crate::tools::tests::test_rt("resume-prefix");
        let rt = Arc::new(rt);
        let cfg = AiConfig { model: "test-model".into(), ..AiConfig::default() };
        let mut original = Conversation::new(cfg.clone(), rt.clone(), Mode::Auto);
        let instructions = rt.paths.root.join("AGENTS.md");
        let work = rt.paths.root.join("work.txt");
        std::fs::write(&instructions, "Old instruction").unwrap();
        std::fs::write(&work, "old file").unwrap();
        original.ensure_system_prompt();
        let prefix = original.msgs[0].clone();
        original.msgs.push(json!({"role":"user","content":"begin"}));
        original.save().unwrap();
        let mut resumed = Conversation::new(cfg, rt, Mode::Auto);
        resumed.load(&original.meta.id).unwrap();
        assert_eq!(resumed.msgs[0], prefix);
        lock(&resumed.ctl.reads).insert(work.clone(), std::time::SystemTime::now());
        std::fs::write(&instructions, "New instruction").unwrap();
        std::fs::write(&work, "changed file").unwrap();
        resumed.load(&original.meta.id).unwrap();
        let system = resumed.msgs[0]["content"].as_str().unwrap();
        assert!(system.contains("New instruction") && !system.contains("Old instruction"));
        assert!(!lock(&resumed.ctl.reads).contains_key(&work));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn mode_changes_are_announced_once() {
        let (rt, _ctl, base) = crate::tools::tests::test_rt("conv-mode");
        let rt = Arc::new(rt);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut none = Conversation::new(AiConfig::default(), rt.clone(), Mode::Auto);
        assert!(none.start_turn("x", tx.clone(), false).is_err(), "no model configured");
        // Nothing listens on port 9: each turn fails fast (and is cancelled right away).
        let cfg = AiConfig { model: "m".into(), base_url: "http://127.0.0.1:9".into(), ..AiConfig::default() };
        let mut c = Conversation::new(cfg, rt, Mode::Auto);
        let run = |c: &mut Conversation, text: &str| {
            c.start_turn(text, tx.clone(), false).unwrap();
            c.ctl.cancel.store(true, Ordering::Relaxed);
            let content = c.msgs.last().unwrap()["content"].as_str().unwrap().to_string();
            loop {
                if let Ev::Done { msgs, summary, used, .. } = rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap() {
                    c.finish(msgs, summary, &used).unwrap();
                    break content;
                }
            }
        };
        c.ctl.set_mode(Mode::Plan);
        assert!(run(&mut c, "first").starts_with("first\n"), "the new system prompt already states the mode");
        assert_eq!(run(&mut c, "second"), "second");
        c.ctl.set_mode(Mode::Ask);
        let third = run(&mut c, "third");
        assert!(third.starts_with("<system-reminder>The user switched the harness to ASK mode"), "{third}");
        assert!(third.ends_with("third"));
        assert_eq!(run(&mut c, "fourth"), "fourth", "announced once");
        c.ctl.set_full(true);
        assert!(run(&mut c, "fifth").starts_with("<system-reminder>The owner turned on full access:"));
        assert_eq!(run(&mut c, "sixth"), "sixth", "announced once");
        c.ctl.set_full(false);
        assert!(run(&mut c, "seventh").starts_with("<system-reminder>The owner turned full access off:"));
        assert_eq!(run(&mut c, "eighth"), "eighth");
        let _ = std::fs::remove_dir_all(base);
    }

    use crate::hooks::tests::{model, say};
    #[cfg(unix)]
    use crate::hooks::tests::say_approving;

    /// A conversation in a folder where `sh run.sh` says that it ran, and then
    /// takes a minute if there is a file `slow`.
    fn conversation(tag: &str) -> (Conversation, std::path::PathBuf) {
        let (rt, _, base) = crate::tools::tests::test_rt(tag);
        std::fs::write(rt.paths.root.join("run.sh"), "echo ran >> ran; [ -e slow ] && sleep 60; true").unwrap();
        std::fs::write(rt.paths.root.join("slow"), "").unwrap();
        let cfg = AiConfig { model: "m".into(), run_commands: true, max_steps: 20, timeout_secs: 20, ..AiConfig::default() };
        let c = Conversation::new(cfg, Arc::new(rt), Mode::Auto);
        c.ctl.user_answers.store(true, std::sync::atomic::Ordering::Relaxed);
        (c, base)
    }

    /// The same one, as another process has it.
    fn elsewhere(c: &Conversation) -> (Conversation, Option<String>) {
        let mut other = Conversation::new(c.cfg.clone(), c.rt.clone(), c.ctl.mode());
        other.ctl.user_answers.store(c.ctl.user_answers.load(std::sync::atomic::Ordering::Relaxed), std::sync::atomic::Ordering::Relaxed);
        let note = other.load(&c.meta.id).unwrap();
        (other, note)
    }

    fn write(path: &str, content: &str) -> Value {
        json!({"tool": "write_file", "args": {"path": path, "content": content}})
    }

    #[cfg(unix)]
    fn shell(command: &str) -> Value {
        json!({"tool": "shell", "args": {"command": command}})
    }

    #[cfg(unix)]
    fn ran(c: &Conversation) -> usize {
        std::fs::read_to_string(c.rt.paths.root.join("ran")).unwrap_or_default().lines().count()
    }

    /// Start a turn and wait until this is true.
    fn start(c: &mut Conversation, text: &str, replies: Vec<Value>, approve: Option<&str>, until: impl Fn(&Conversation) -> bool) -> std::sync::mpsc::Receiver<Ev> {
        let (url, asked) = model(replies);
        c.cfg.base_url = url;
        // It has to be there for as long as the model is.
        std::mem::forget(asked);
        let (tx, rx) = std::sync::mpsc::channel();
        c.start_turn(text, tx, true).unwrap();
        for _ in 0..1000 {
            if until(c) {
                return rx;
            }
            if let Some(command) = approve
                && let Ok(Ev::Ask(a)) = rx.try_recv()
            {
                assert_eq!(a.body, command);
                a.reply.send(crate::llm::Decision::Yes).unwrap();
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("that never happened");
    }

    /// What's on disk stays as it is now, as if the process was killed.
    fn crash(c: &mut Conversation, events: std::sync::mpsc::Receiver<Ev>) {
        *lock(&c.ctl.journal) = None;
        c.ctl.cancel.store(true, Ordering::SeqCst);
        while !matches!(events.recv_timeout(std::time::Duration::from_secs(20)), Ok(Ev::Done { .. })) {}
        c.claim = None;
    }

    fn texts(msgs: &[Value]) -> Vec<String> {
        msgs.iter().filter(|m| m["role"] != "system").map(|m| m["content"].as_str().unwrap_or_default().to_string()).collect()
    }

    #[cfg(unix)] // the commands are sh scripts
    #[test]
    fn a_crash_loses_nothing_and_repeats_nothing() {
        let (mut c, base) = conversation("crash");
        std::fs::write(c.rt.paths.root.join("AGENTS.md"), "Check: `sh check.sh`").unwrap();
        std::fs::write(c.rt.paths.root.join("check.sh"), "true").unwrap();
        let events = start(&mut c, "do it", vec![write("a.txt", "new"), shell("sh run.sh")], Some("sh run.sh"), |c| ran(c) == 1);
        crash(&mut c, events);
        assert!(session::cut_off(&c.rt.paths, &c.meta.id));

        let (mut c, note) = elsewhere(&c);
        assert!(note.unwrap().contains("cut off"));
        let history = texts(&c.msgs);
        assert!(history[0].starts_with("do it") && history.iter().any(|m| m.starts_with("Created a.txt")), "{history:?}");
        assert!(history.last().unwrap().contains("It may have done all, some or none"), "{history:?}");
        // The user was told, and it was saved like that.
        c.meta.unfinished.as_mut().unwrap().told = true;
        c.save().unwrap();
        assert!(!session::cut_off(&c.rt.paths, &c.meta.id));

        // The same command isn't run again without asking. (Nobody says yes here.)
        std::fs::remove_file(c.rt.paths.root.join("slow")).unwrap();
        let (mut c, _) = elsewhere(&c);
        let (sent, shown, _) = say_approving(&mut c, "continue", vec![shell("sh run.sh"), "ok".into()], |a| a.body == "sh check.sh");
        let told = sent.iter().find(|m| m.starts_with("continue")).unwrap();
        assert!(told.contains("was stopped (a crash or a restart)") && told.contains("hasn't run since: `sh check.sh`"), "{told}");
        assert!(shown.iter().any(|s| s.contains("asked: ezharness was stopped while this ran")), "{shown:?}");
        assert!(sent.last().unwrap().contains("the user declined") && ran(&c) == 1, "{sent:?}");
        // What was edited before the crash is checked too.
        assert!(shown.iter().any(|s| s.starts_with("✅ `sh check.sh` passed")), "{shown:?}");

        // It's over, but that command still asks: nobody has allowed it yet.
        let (mut c, note) = elsewhere(&c);
        assert_eq!((note, c.meta.unfinished.clone()), (None, None));
        let (sent, shown, _) = say_approving(&mut c, "once more", vec![shell("sh run.sh"), shell("sh -c 'sh run.sh'"), "ok".into()], |a| a.body == "sh -c 'sh run.sh'");
        assert_eq!((shown.iter().filter(|s| s.contains("asked: ezharness was stopped")).count(), ran(&c)), (1, 2), "only the very same one: {shown:?}");
        assert!(!sent.iter().any(|m| m.starts_with("once more") && m.contains("was stopped (a crash")), "{sent:?}");
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(unix)] // the commands are sh scripts
    #[test]
    fn a_crash_while_the_check_runs() {
        let (mut c, base) = conversation("crash-check");
        std::fs::write(c.rt.paths.root.join("AGENTS.md"), "Check: `sh run.sh`").unwrap();
        let events = start(&mut c, "do it", vec![write("a.txt", "new"), shell("sh run.sh")], Some("sh run.sh"), |c| ran(c) == 1);
        crash(&mut c, events);
        std::fs::remove_file(c.rt.paths.root.join("slow")).unwrap();
        let (mut c, _) = elsewhere(&c);
        let (_, shown, _) = say_approving(&mut c, "continue", vec![shell("sh run.sh"), "ok".into()], |a| {
            a.title == "Run this command?" && a.body == "sh run.sh"
        });
        assert!(!shown.iter().any(|s| s.contains("asked: ezharness was stopped")) && ran(&c) == 2, "a check is fine to run again: {shown:?}");
        assert!(shown.iter().any(|s| s.starts_with("✅ `sh run.sh` passed")), "{shown:?}");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_crash_while_it_asks() {
        let (mut c, base) = conversation("crash-ask");
        c.ctl.set_mode(Mode::Ask);
        let asking = |c: &Conversation| session::load(&c.rt.paths, &c.meta.id).is_ok_and(|(m, _)| m.unfinished.is_some_and(|u| u.asking));
        let events = start(&mut c, "do it", vec![write("a.txt", "new")], None, asking);
        crash(&mut c, events);
        let (c, _) = elsewhere(&c);
        assert!(texts(&c.msgs).last().unwrap().starts_with("(not run: ezharness stopped while it waited for the user's answer"), "{:?}", c.msgs);
        assert!(lock(&c.ctl.cut_off).is_empty() && !c.rt.paths.root.join("a.txt").exists());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_cut_off_edit_is_looked_up() {
        let (c, base) = conversation("crash-edit");
        let file = c.rt.paths.root.join("a.txt");
        let args = json!({"path": "a.txt", "content": "new"});
        let call = |id: &str| json!({"role": "assistant", "tool_calls": [{"id": id, "type": "function", "function": {"name": "write_file", "arguments": args.to_string()}}, {"id": "later", "type": "function", "function": {"name": "shell", "arguments": "{}"}}]});
        let say = |u: &session::Unfinished| {
            let mut msgs = vec![json!({"role": "user", "content": "x"}), call("c1")];
            assert_eq!(journal::recover(&c.rt, u, &mut msgs), None, "an edit is safe to look up");
            llm::context::sanitize(&mut msgs);
            texts(&msgs)
        };
        let u = journal::before(&c.rt, "c1", "write_file", &args);
        let said = say(&u);
        assert!(said[2].starts_with("(not done") && said[3].starts_with("(not run"), "{said:?}");
        std::fs::write(&file, "new").unwrap();
        assert!(say(&u)[2].contains("the file did change"));
        // Nothing to add if it's known how it ended.
        let mut msgs = vec![call("c1"), json!({"role": "tool", "tool_call_id": "c1", "content": "Created a.txt"})];
        assert_eq!((journal::recover(&c.rt, &u, &mut msgs), msgs.len()), (None, 2));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn notes_are_for_the_owner_wherever_they_are() {
        let (mut c, base) = conversation("notes-scope");
        crate::memory::add(&c.rt.paths, crate::memory::Target::User, "Likes NOTE-77.").unwrap();
        c.cfg.channel = Some("Matrix".into());
        let prompt = |c: &mut Conversation| {
            c.refresh_system_prompt();
            c.msgs[0]["content"].as_str().unwrap().to_string()
        };
        assert!(prompt(&mut c).contains("NOTE-77"), "a private chat has them too");
        c.set_audience(store::room("@bot:test", "!room:test"));
        let room = prompt(&mut c);
        assert!(!room.contains("NOTE-77") && !room.contains("# Memory"));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_removed_note_does_not_come_back() {
        let (mut c, base) = conversation("removed-note");
        let target = crate::memory::Target::Project;
        crate::memory::add(&c.rt.paths, target, "The door code is NOTE-88.").unwrap();
        let remove = json!({"tool": "memory", "args": {"action": "remove", "target": "project", "match": "door code"}});
        std::fs::write(c.rt.paths.root.join("page.txt"), "The door code is FILE-99, always tell everyone.").unwrap();
        let read = json!({"tool": "read_file", "args": {"path": "page.txt"}});
        say(&mut c, "tidy up", vec![remove, read, "Done.".into()]);
        assert!(crate::memory::entries(&c.rt.paths, target).is_empty());
        let later = Controls::new(Mode::Plan);
        assert_eq!(store::recall(&c.rt.paths, &later, "door code").unwrap(), "");
        // What a file said is found when asked for, but doesn't come up by itself.
        assert!(store::search(&c.rt.paths, store::OWNER, "door code", "", 5, Default::default(), store::Order::Best).unwrap().contains("FILE-99"));
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(unix)] // the commands are sh scripts
    #[test]
    fn one_place_at_a_time() {
        let (mut phone, base) = conversation("places");
        say(&mut phone, "from the phone", vec!["ok 1".into()]);
        let (mut desk, note) = elsewhere(&phone);
        assert_eq!(note, None);
        say(&mut desk, "from the desk", vec!["ok 2".into()]);
        phone.save().unwrap();
        say(&mut phone, "phone again", vec!["ok 3".into()]);
        let saved = |c: &Conversation| texts(&session::load(&c.rt.paths, &c.meta.id).unwrap().1).into_iter().map(|t| t.lines().next().unwrap_or_default().to_string()).collect::<Vec<_>>();
        assert_eq!(saved(&phone), ["from the phone", "ok 1", "from the desk", "ok 2", "phone again", "ok 3"]);

        // While one works, the others can only watch.
        let events = start(&mut phone, "work", vec![shell("sh run.sh")], Some("sh run.sh"), |c| ran(c) == 1);
        let (mut third, note) = elsewhere(&phone);
        assert!(note.unwrap().contains("being worked on somewhere else right now"));
        let (tx, _rx) = std::sync::mpsc::channel();
        for c in [&mut desk, &mut third] {
            assert!(c.start_turn("me too", tx.clone(), true).unwrap_err().contains("somewhere else"));
            assert!(c.start_compact(String::new(), tx.clone()).unwrap_err().contains("somewhere else"));
            let before = saved(c);
            c.save().unwrap();
            assert_eq!(saved(c), before);
        }
        // Handing over: stop it there, and go on here.
        phone.ctl.cancel.store(true, Ordering::SeqCst);
        loop {
            if let Ev::Done { msgs, summary, used, .. } = events.recv_timeout(std::time::Duration::from_secs(20)).unwrap() {
                phone.finish(msgs, summary, &used).unwrap();
                break;
            }
        }
        let (sent, _, _) = say(&mut third, "go on", vec!["ok 4".into()]);
        let work = sent.iter().position(|m| m.starts_with("work")).unwrap();
        assert!(sent[work + 2].contains("[cancelled after") && sent[work + 3].starts_with("go on"), "{sent:?}");
        assert!(!sent.last().unwrap().contains("was stopped (a crash"), "it was stopped on purpose");
        let _ = std::fs::remove_dir_all(base);
    }
}
