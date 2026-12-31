//! Where a turn is, saved at every step: a crash or a restart doesn't lose the
//! work. And what is known about the step that was cut off.
use crate::llm::{self, RunUsage, Turn};
use crate::rt::{lock, Controls, Runtime};
use crate::session::{self, Meta, Unfinished};
use crate::native_memory::{self as store, Event, Save};
use crate::tools::ToolCtx;
use crate::verify;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// A running turn's session file.
pub struct Journal {
    /// The session as it was when the turn began.
    start: Meta,
    /// What was saved last.
    meta: Meta,
    events: Vec<Event>,
    began: bool,
    projection: Option<Vec<Value>>,
}

impl Journal {
    pub fn new(start: &Meta) -> Self {
        Journal { start: start.clone(), meta: start.clone(), events: Vec::new(), began: false, projection: None }
    }

    /// The turn got this far. `now` says what it does next.
    pub fn step(&mut self, t: &Turn, msgs: &[Value], summary: &str, used: &RunUsage, now: Unfinished) -> Result<(), String> {
        self.meta = self.start.clone();
        self.meta.add_usage(&t.cfg.model, used);
        fill(&mut self.meta, &t.ctl, &t.cfg.model, msgs, summary);
        self.meta.unfinished = Some(now);
        self.meta.alone = t.ctl.unattended().then(|| self.start.alone.clone().unwrap_or_default());
        let meta = self.meta.clone();
        self.flush_pending(&t.rt.paths, &meta, msgs, &t.ctl, None)
    }

    pub fn record(&mut self, event: Event) {
        self.events.push(event);
    }

    pub fn flush_pending(&mut self, paths: &crate::paths::Paths, meta: &Meta, msgs: &[Value], ctl: &Controls, finished: Option<bool>) -> Result<(), String> {
        let project = store::active_project(paths, ctl)?;
        let messages = msgs.iter().filter(|m| m["role"] != "system");
        let from = self.projection.as_ref().map(|before| before.iter().zip(messages.clone())
            .take_while(|(a,b)| *a == *b).count());
        store::save(paths, meta, Some(msgs), Save::Step {
            events: &self.events, new_turn: !self.began, project, from, finished,
        })?;
        let before = self.projection.get_or_insert_with(Vec::new);
        let prefix = from.unwrap_or(0);
        before.truncate(prefix);
        before.extend(messages.skip(prefix).cloned());
        self.began = true;
        self.events.clear();
        Ok(())
    }

    /// The same step, but its recovery metadata changed.
    fn again(&mut self, rt: &Runtime, ctl: &Controls) -> Result<(), String> {
        if self.began {
            self.meta.unchecked = lock(&ctl.unchecked).clone();
            store::save(&rt.paths, &self.meta, None, Save::State)?;
        }
        Ok(())
    }
}

/// What someone said while the agent was busy.
pub fn record_said(ctl: &Controls, m: &crate::rt::Said) {
    if let Some(j) = lock(&ctl.journal).as_mut() {
        let said = m.typed.as_ref().unwrap_or(&m.text);
        j.record(Event::new("user", json!({"role": "user", "content": said, "typed": m.typed.is_some(), "spoken": m.spoken})).with_origin(m.actor.clone(), m.id.clone()));
    }
}

pub fn record(ctl: &Controls, kind: &str, message: Value) {
    if let Some(j) = lock(&ctl.journal).as_mut() {
        j.record(Event::new(kind, message));
    }
}

/// What the session file says besides the messages.
pub fn fill(meta: &mut Meta, ctl: &Controls, model: &str, msgs: &[Value], summary: &str) {
    meta.updated = session::now();
    meta.turns = meta.turns.max(llm::turn_count(msgs));
    meta.summary = summary.to_string();
    meta.model = model.to_string();
    meta.todos = lock(&ctl.todos).clone();
    meta.unchecked = lock(&ctl.unchecked).clone();
    meta.cut_off = lock(&ctl.cut_off).clone();
}

/// The tool call is waiting for the user (or not anymore), so it hasn't run yet.
pub fn asking(ctx: &ToolCtx, asking: bool) {
    // What a sub-agent asks is part of a `delegate` that did run.
    if ctx.depth == 0 && let Some(j) = lock(&ctx.ctl.journal).as_mut() {
        if let Some(u) = j.meta.unfinished.as_mut() {
            u.asking = asking;
        }
        let _ = j.again(ctx.rt, ctx.ctl);
    }
}

/// A sub-agent edited something.
pub fn edited(t: &Turn) {
    if let Some(j) = lock(&t.ctl.journal).as_mut() {
        let _ = j.again(&t.rt, &t.ctl);
    }
}

/// The tool call that is about to run.
pub fn before(rt: &Runtime, id: &str, name: &str, args: &Value) -> Unfinished {
    Unfinished { call: Some(id.to_string()), before: file_hash(rt, name, args), ..Unfinished::default() }
}

/// What the file that an edit is about is now. Empty if there is none.
fn file_hash(rt: &Runtime, name: &str, args: &Value) -> Option<String> {
    if !matches!(name, "write_file" | "edit_file") {
        return None;
    }
    let path = rt.jail.resolve(args["path"].as_str()?).ok()?;
    Some(std::fs::read(path).map(|b| Sha256::digest(b).iter().map(|b| format!("{b:02x}")).collect()).unwrap_or_default())
}

/// The turn was cut off: say in the history what is known about the call that
/// ran. Returns that call if it may have done its work, whatever that was.
pub fn recover(rt: &Runtime, u: &Unfinished, msgs: &mut Vec<Value>) -> Option<Value> {
    let id = u.call.as_deref()?;
    let at = msgs.iter().rposition(|m| m["role"] == "assistant")?;
    let call = msgs[at]["tool_calls"].as_array()?.iter().find(|c| c["id"] == id)?;
    if msgs[at..].iter().any(|m| m["tool_call_id"] == id) {
        return None;
    }
    let name = call["function"]["name"].as_str().unwrap_or_default().to_string();
    let args: Value = serde_json::from_str(call["function"]["arguments"].as_str().unwrap_or_default()).unwrap_or_default();
    let waited = u.asking || name == "ask_user" || name == "exit_plan";
    let known = if waited {
        "not run: ezharness stopped while it waited for the user's answer. That question is gone, so ask again if it still matters"
    } else if let Some(before) = &u.before {
        if file_hash(rt, &name, &args).as_ref() == Some(before) {
            "not done: ezharness stopped before the file changed"
        } else {
            "cut off: ezharness stopped while this ran, and the file did change. Read it before you edit it again"
        }
    } else {
        "cut off: ezharness stopped while this ran. It may have done all, some or none of its work, so look at what's there before you run it again"
    };
    msgs.push(json!({"role": "tool", "tool_call_id": id, "content": format!("({known}.)")}));
    (!waited && matches!(name.as_str(), "shell" | "plugin" | "host_admin")).then(|| json!({"name": name, "args": args}))
}

/// What the agent has to know when the user writes again.
pub fn reminder(rt: &Runtime, ctl: &Controls, asked: bool) -> String {
    let go_on = if asked { "If the user wants you to go on," } else { "The user isn't there, so go on by yourself until it's done:" };
    let mut s = format!("ezharness was stopped (a crash or a restart) while you worked on the user's previous message. The history ends where you were. {go_on} look at what's really there first, and don't repeat anything that may have happened already.");
    let checks = verify::pending(rt, ctl);
    if !checks.is_empty() {
        s.push_str(&format!(" You had edited files, and the project's check hasn't run since: {}. Run it before you say you're done.", checks.join(", ")));
    }
    s
}
