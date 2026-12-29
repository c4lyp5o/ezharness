//! Run one scheduled research turn when the gateway has no chat work.
use super::{Gateway, Input, log, render};
use crate::jobs::{self, Destination, HostAction, Job, Reason, Status, Store, Whose};
use crate::llm::{self, Ev};
use crate::rt::Controls;
use crate::reminders;
use std::collections::HashMap;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc};
use std::time::{Duration, Instant};

const RUN_LIMIT: Duration = Duration::from_secs(300);
const DELIVERY_LIMIT: Duration = Duration::from_secs(35);
const RETRY: Duration = Duration::from_secs(300);
const HOST_LIMIT: Duration = Duration::from_secs(120);
const HOST_CAP: usize = 16 * 1024;
const HOST_SHOWN: usize = 3000;

/// How a host job ended, as the gateway needs to know it. Output is untrusted text.
pub struct HostResult {
    /// What to tell the owner. None: it succeeded and said nothing.
    pub report: Option<String>,
    pub failed: bool,
    /// true: the run was stopped before it finished (cancelled, disconnected,
    /// timed out at the scheduler deadline, or the gateway shut down first).
    /// A runner that crashed isn't: the owner hears about that.
    pub stopped: bool,
}

impl HostResult {
    fn failed(id: u64, what: &str) -> Self {
        Self { report: Some(format!("**Host job #{id}**\n\n{what}")), failed: true, stopped: false }
    }
    fn panic(id: u64) -> Self {
        Self::failed(id, "Failed: the runner stopped unexpectedly.")
    }
}

#[derive(Default)]
pub(super) struct Scheduler {
    pub(super) enabled: bool,
    account: String,
    online_since: i64,
    next_poll: Option<Instant>,
    running: Option<Running>,
    /// The user asked for the run that's going on, so they hear how it went.
    asked: bool,
    delivery: Option<Delivery>,
    /// How runs (job, occurrence) ended that couldn't be saved yet, like with a
    /// full disk. The job doesn't run again while the store says it's running.
    unsaved: HashMap<(u64, i64), (Status, Option<Reason>)>,
    last_error: Option<String>,
    /// Who last wrote in each chat that's private enough for this.
    owners: HashMap<String, String>,
    /// Reminders on their way: (id, due, until when to wait for an answer).
    reminding: HashMap<u64, (u64, i64, Instant)>,
    /// When to try again to send a reminder.
    again: HashMap<u64, Instant>,
    next_look: Option<Instant>,
}

struct Running {
    id: u64,
    occurrence: i64,
    destination: Destination,
    ctl: Controls,
    deadline: Instant,
    /// Gateway-side join handle for a host run: shutdown cancels it and waits
    /// briefly for the process group to be killed and reaped.
    #[cfg(target_os = "linux")]
    host: Option<HostHandle>,
}

#[cfg(target_os = "linux")]
struct HostHandle {
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

#[cfg(target_os = "linux")]
impl HostHandle {
    /// Ask the runner to stop, then wait a short bound for it to kill and reap
    /// the process group. Never blocks indefinitely (a script stuck in
    /// uninterruptible sleep inside the runner is left behind, not hung on).
    /// Did it stop?
    fn stop_and_join(self) -> bool {
        self.cancel.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !self.done.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let done = self.done.load(Ordering::SeqCst);
        if done {
            let _ = self.thread.join();
        }
        done
    }
}

struct Delivery {
    id: u64,
    occurrence: i64,
    req: u64,
    deadline: Instant,
    sent_status: Status,
    reason: Option<Reason>,
}

impl Scheduler {
    pub(super) fn ready(&mut self, enabled: bool, account: &str) {
        self.account = if self.enabled && enabled { account.into() } else { String::new() };
        // The connector can only begin new occurrences once it is ready.
        self.online_since = jobs::now() + 1;
        self.next_poll = None;
    }

    pub(super) fn busy(&self) -> bool { self.running.is_some() }

    /// A job that's running, for tests: its controls.
    #[cfg(test)]
    pub(super) fn pretend_running(&mut self) -> Controls {
        let ctl = Controls::new(crate::config::Mode::Auto);
        let destination = Destination { account: String::new(), chat: "!jobs".into(), owner: String::new() };
        self.running = Some(Running { id: 1, occurrence: 0, destination, ctl: ctl.clone(), deadline: Instant::now() + RUN_LIMIT, #[cfg(target_os = "linux")] host: None });
        ctl
    }

    pub(super) fn on(&self) -> bool { !self.account.is_empty() }

    pub(super) fn heard(&mut self, chat: &str, from: &str, private: bool) {
        if private {
            self.owners.insert(chat.into(), from.into());
        } else {
            self.owners.remove(chat);
        }
    }

    /// Where the agent's reminders go that are set in this chat.
    pub(super) fn destination(&self, chat: &str) -> Option<Destination> {
        let owner = self.owners.get(chat).filter(|_| self.on())?;
        Some(Destination { account: self.account.clone(), chat: chat.into(), owner: owner.clone() })
    }

    pub(super) fn disconnected(&mut self) {
        self.reminding.clear();
        self.interrupt();
    }

    pub(super) fn interrupt(&self) {
        if let Some(r) = &self.running {
            r.ctl.cancel.store(true, Ordering::SeqCst);
            // The same flag stops a running host script (polled in host_job::run).
            #[cfg(target_os = "linux")]
            if let Some(h) = &r.host {
                h.cancel.store(true, Ordering::SeqCst);
            }
        }
    }

    fn remember_error(&mut self, error: Option<String>) {
        if error != self.last_error {
            if let Some(e) = &error {
                log(e.clone());
            }
            self.last_error = error;
        }
    }
}

impl Gateway {
    pub(super) fn job_command(&mut self, chat: &str, owner: &str, private: bool, args: &str) {
        if self.scheduler.account.is_empty() || !private {
            self.out.say(chat, "Scheduled jobs need an encrypted direct chat and a connector that supports them.", true);
            return;
        }
        let dest = Destination { account: self.scheduler.account.clone(), chat: chat.into(), owner: owner.into() };
        let done = match args.split_once(char::is_whitespace) {
            Some(("run", id)) => Some(self.run_now(&dest, id).unwrap_or_else(|e| format!("❌ **Not started.** {e}"))),
            Some(("move", id)) => Some(self.move_here(&dest, id).unwrap_or_else(|e| format!("❌ **Not moved.** {e}"))),
            _ => None,
        };
        if let Some(text) = done {
            self.send_private(&dest, &text);
            return;
        }
        let whose = self.whose(&dest);
        let action = || -> Result<String, String> {
            let store = Store::new(&self.rt.paths)?;
            let now = jobs::now();
            if args.is_empty() || args == "list" {
                let reminders = reminders::list(&self.rt.paths, whose)?;
                let reminders = if reminders.is_empty() { String::new() } else { format!("🔔 **Reminders**\n\n{}\n\n", reminders.iter().map(|r| render::escape(r)).collect::<Vec<_>>().join("\n\n")) };
                return store.list(whose, now).map(|s| format!("{reminders}🔬 **Jobs**\n\n{s}\n\n`!jobs add 07:00 +08:00 research prompt` · `!jobs run ID` · `!jobs history ID` · `!jobs pause ID` · `!jobs move ID` (reply in this room) · `!jobs cancel ID`"));
            }
            let (verb, arg) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
            match verb {
                "add" => {
                    let add = || {
                        let (daily, prompt) = jobs::add_args(arg.trim())?;
                        Ok((store.add(dest.clone(), daily, prompt, now)?, daily.next(now)))
                    };
                    match add() {
                        Ok((id, next)) => Ok(format!("✅ **Scheduled job #{id}.** It runs every day, starting {next}.\n\n`!jobs` lists your jobs · `!jobs cancel {id}` removes this one")),
                        Err::<_, String>(e) => Err(format!("❌ **Not scheduled.** {e}\n\nFor example: `!jobs add 07:00 +08:00 Find today's AI news`")),
                    }
                }
                "host" => {
                    #[cfg(not(target_os = "linux"))]
                    return Err("Host jobs are only available on Linux.".into());
                    // Runs outside the sandbox: only the owner's verified direct chat.
                    if self.out.private.get(chat).map(String::as_str) != Some(owner) {
                        return Err("❌ **Not scheduled.** Host jobs need your verified encrypted direct chat with the bot, linked as its owner.".into());
                    }
                    let add = || {
                        let req = jobs::host_args(arg, now)?;
                        if !std::fs::metadata(&req.interpreter).is_ok_and(|m| m.is_file()) {
                            return Err("The interpreter is not an existing file.".to_string());
                        }
                        #[cfg(target_os = "linux")]
                        if std::fs::metadata(&req.interpreter).is_ok_and(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o111 == 0) {
                            return Err("The interpreter is not a program: it can't be run.".to_string());
                        }
                        #[cfg(target_os = "linux")]
                        check_reach(&req.interpreter, &req.script, &agent_folders(&self.rt))?;
                        let bytes = jobs::read_script(&req.script)?;
                        let action = HostAction::new(req.interpreter, req.script, req.args, &bytes)?;
                        let id = store.add_host(dest.clone(), req.schedule, action.clone(), now)?;
                        Ok::<_, String>(format!(
                            "✅ **Host job #{id} scheduled.**\n\n⚠️ It runs **outside the sandbox, on this computer, with your user's rights**, and posts here only when it prints something, fails or times out (120 seconds). The interpreter and anything the script calls are not pinned, only the script bytes.\n\nInterpreter: {}\nScript: {}\nArguments: {}\nSHA-256: `{}…` (it runs only while the file is unchanged)\nSchedule: {}\n\n`!jobs run {id}` tries it now · `!jobs cancel {id}` removes it",
                            render::code(&action.interpreter), render::code(&action.script),
                            if action.args.is_empty() { "none".into() } else { action.args.iter().map(|a| render::code(a)).collect::<Vec<_>>().join(" ") },
                            &action.sha256[..12], req.schedule.describe(now)))
                    };
                    add().map_err(|e| format!("❌ **Not scheduled.** {}\n\nFor example: `!jobs host every 30m /usr/bin/python3 /home/me/check.py`", render::escape(&e)))
                }
                "history" => store.history(jobs::job_id(arg)?, whose, now),
                "pause" | "resume" => store.pause(jobs::job_id(arg)?, whose, verb == "pause", now),
                "cancel" | "delete" | "remove" => match reminders::id(arg) {
                    Some(id) => reminders::cancel(&self.rt.paths, id, whose),
                    None => store.cancel(jobs::job_id(arg)?, whose),
                },
                _ => Err("Use `!jobs add HH:MM +HH:MM research prompt`, `!jobs host every 30m INTERPRETER SCRIPT`, `!jobs run ID`, `!jobs history ID`, `!jobs pause ID`, `!jobs resume ID`, `!jobs move ID` or `!jobs cancel ID`.".into()),
            }
        };
        let text = action().unwrap_or_else(|e| e);
        self.scheduler.next_poll = None;
        self.send_private(&dest, &text);
    }

    /// What this chat may manage: in one that's verified as the owner's, also
    /// what they have in their other chats.
    fn whose<'a>(&self, dest: &'a Destination) -> Whose<'a> {
        if self.out.private.get(&dest.chat) == Some(&dest.owner) { Whose::Owner(dest) } else { Whose::Here(dest) }
    }

    /// Have a job or a reminder, or all of them, reply in this chat from now on.
    fn move_here(&mut self, dest: &Destination, what: &str) -> Result<String, String> {
        if !matches!(self.whose(dest), Whose::Owner(_)) {
            return Err("Send this in your verified encrypted direct chat with the bot, linked as its owner.".into());
        }
        let (all, paths) = (what.trim() == "all", &self.rt.paths);
        let reminder = reminders::id(what);
        let jobs = if reminder.is_some() { vec![] } else { Store::new(paths)?.move_to(if all { None } else { Some(jobs::job_id(what)?) }, dest)? };
        let reminders = if all || reminder.is_some() { reminders::move_to(paths, reminder, dest)? } else { vec![] };
        if let Some(r) = self.scheduler.running.as_mut().filter(|r| jobs.contains(&r.id)) {
            r.destination = dest.clone();
        }
        let moved: Vec<_> = jobs.iter().map(|id| format!("#{id}")).chain(reminders.iter().map(|id| format!("r{id}"))).collect();
        Ok(if moved.is_empty() { "Nothing to move: that's already in this room.".into() } else { format!("✅ **Moved here:** {}. The schedule stays the same.", moved.join(", ")) })
    }

    /// Run a job now, whatever its schedule. It replies where it always does.
    fn run_now(&mut self, dest: &Destination, id: &str) -> Result<String, String> {
        let id = jobs::job_id(id.trim())?;
        if self.scheduler.running.is_some() || self.scheduler.delivery.is_some() {
            return Err("Another job is running. Try again when it's done.".into());
        }
        let (job, occurrence) = Store::new(&self.rt.paths)?.claim_now(id, self.whose(dest), jobs::now())?;
        let place = if job.destination.chat == dest.chat { "" } else { " in the room it replies in" };
        self.start_job(job, occurrence);
        self.scheduler.asked = true;
        Ok(format!("▶️ **Running job #{id} now.** You'll get a message{place} when it's done. Its schedule stays the same."))
    }

    fn send_private(&mut self, dest: &Destination, text: &str) -> u64 {
        let req = self.out.conn.next_req();
        self.out.conn.send(super::Out::PrivateSend {
            req, chat: dest.chat.clone(), owner: dest.owner.clone(), text: render::clip(text, self.out.max_len),
        });
        req
    }

    /// Unlike research, these don't wait for a chat to finish.
    pub(super) fn tick_reminders(&mut self) {
        let now = Instant::now();
        if !self.out.conn.ready || !self.scheduler.on() || self.scheduler.next_look.is_some_and(|t| now < t) {
            return;
        }
        self.scheduler.next_look = Some(now + Duration::from_secs(5));
        self.scheduler.reminding.retain(|_, (.., until)| now < *until);
        let due = match reminders::due(&self.rt.paths, &self.scheduler.account, &self.allow, jobs::now()) {
            Ok(due) => due,
            Err(e) => return self.scheduler.remember_error(Some(e)),
        };
        for r in due {
            let going = self.scheduler.reminding.values().any(|(id, ..)| *id == r.id);
            if going || self.scheduler.again.get(&r.id).is_some_and(|t| now < *t) {
                continue;
            }
            let req = self.send_private(&r.destination, &r.message(jobs::now()));
            self.scheduler.reminding.insert(req, (r.id, r.due, now + Duration::from_secs(120)));
        }
    }

    pub(super) fn reminded(&mut self, req: u64, ok: bool) {
        let Some((id, due, _)) = self.scheduler.reminding.remove(&req) else { return };
        self.scheduler.again.remove(&id);
        if !ok {
            self.scheduler.again.insert(id, Instant::now() + RETRY);
        } else if let Err(e) = reminders::sent(&self.rt.paths, id, due, jobs::now()) {
            // Once it's on disk again, it may come twice. Better than in a loop.
            self.scheduler.again.insert(id, Instant::now() + RETRY);
            self.scheduler.remember_error(Some(e));
        }
    }

    /// Stop what runs, and save that: else the job waits, after a restart, until
    /// the run is old enough to be sure that it's over. A late result finds no
    /// run, and is dropped.
    pub(super) fn shutdown_jobs(&mut self) {
        self.scheduler.interrupt();
        self.complete_delivery(None, false);
        let Some(r) = self.scheduler.running.take() else { return };
        // A host script must not outlive the gateway: its runner gets a short
        // time to kill and reap the process group. If it can't, the script may
        // still be there, so then the job does wait.
        #[cfg(target_os = "linux")]
        if let Some(h) = r.host {
            if h.stop_and_join() {
                self.save_job_status(r.id, r.occurrence, Status::Stopped, Some(Reason::HostStopped));
            }
            return;
        }
        self.save_job_status(r.id, r.occurrence, Status::Stopped, Some(Reason::Preempted));
    }

    pub(super) fn tick_jobs(&mut self) {
        if !self.scheduler.enabled {
            return;
        }
        let now = Instant::now();
        if self.scheduler.delivery.as_ref().is_some_and(|d| now >= d.deadline) {
            self.complete_delivery(None, false);
        }
        if self.scheduler.running.as_ref().is_some_and(|r| now >= r.deadline) {
            self.scheduler.interrupt();
        }
        if self.scheduler.next_poll.is_some_and(|t| now < t) {
            return;
        }
        for ((id, occurrence), (status, reason)) in self.scheduler.unsaved.clone() {
            self.save_job_status(id, occurrence, status, reason);
        }
        let running = self.scheduler.running.as_ref();
        self.scheduler.next_poll = Some(now + Duration::from_secs(if running.is_some() { 1 } else { 5 }));
        if !self.out.conn.ready || self.scheduler.account.is_empty() {
            return;
        }
        let tick = || -> Result<Option<(Job, i64)>, String> {
            let store = Store::new(&self.rt.paths)?;
            if let Some(r) = running {
                if !store.active(r.id)? {
                    self.scheduler.interrupt();
                }
                return Ok(None);
            }
            let now = jobs::now();
            store.record_missed(now, self.scheduler.online_since, &self.scheduler.account, &self.allow)?;
            // Jobs run alongside chat turns, one job at a time.
            if self.scheduler.delivery.is_some() {
                return Ok(None);
            }
            store.claim(now, self.scheduler.online_since, &self.scheduler.account, &self.allow)
        };
        match tick() {
            Ok(Some((job, occurrence))) => self.start_job(job, occurrence),
            Ok(None) => self.scheduler.remember_error(None),
            Err(e) => {
                if running.is_some() {
                    self.scheduler.interrupt();
                }
                self.scheduler.remember_error(Some(e));
            }
        }
    }

    pub(super) fn start_job(&mut self, job: Job, occurrence: i64) {
        self.scheduler.asked = false;
        if let Some(action) = job.host.clone() {
            // Owner-approved program, not a model turn. Its output goes to nobody but the owner.
            let ctl = Controls::new(crate::config::Mode::Auto);
            let id = job.id;
            #[cfg(target_os = "linux")]
            let host = {
                let folders = agent_folders(&self.rt);
                let cancel = Arc::new(AtomicBool::new(false));
                let done = Arc::new(AtomicBool::new(false));
                let (run_flag, finished) = (cancel.clone(), done.clone());
                let main = self.tx.clone();
                let thread = std::thread::spawn(move || {
                    // A panic must still end the run, or the one-job-at-a-time slot stays taken.
                    let result = std::panic::catch_unwind(|| run_host_inner(id, &action, &folders, &run_flag))
                        .unwrap_or_else(|_| HostResult::panic(id));
                    finished.store(true, Ordering::SeqCst);
                    let _ = main.send(Input::HostJobDone(result));
                });
                Some(HostHandle { cancel, done, thread })
            };
            #[cfg(not(target_os = "linux"))]
            let host = unreachable!("host jobs are claimed only on Linux");
            #[cfg(not(target_os = "linux"))]
            let _ = &host;
            self.scheduler.running = Some(Running { id, occurrence, destination: job.destination, ctl, deadline: Instant::now() + RUN_LIMIT, #[cfg(target_os = "linux")] host });
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctl = match llm::spawn_research(self.rt.clone(), self.cfg.clone(), &job.prompt, tx) {
            Ok(ctl) => ctl,
            Err(e) => {
                self.deliver_job(job.id, occurrence, &job.destination, &e, Status::Failed, Some(Reason::Research));
                return;
            }
        };
        self.scheduler.running = Some(Running { id: job.id, occurrence, destination: job.destination, ctl, deadline: Instant::now() + RUN_LIMIT, #[cfg(target_os = "linux")] host: None });
        let main = self.tx.clone();
        std::thread::spawn(move || {
            let outcome = loop {
                match rx.recv() {
                    Ok(Ev::Done { msgs, error, .. }) => {
                        break if let Some(e) = error {
                            Err(e)
                        } else {
                            msgs.iter().rev().find(|m| m["role"] == "assistant" && m["tool_calls"].as_array().is_none_or(Vec::is_empty))
                                .and_then(|m| m["content"].as_str()).filter(|text| !text.trim().is_empty())
                                .map(str::to_owned).ok_or_else(|| "The job returned no digest.".into())
                        };
                    }
                    Ok(Ev::Ask(a)) => { let _ = a.reply.send(llm::Decision::No(None)); }
                    Ok(Ev::Question(q)) => { let _ = q.reply.send(None); }
                    Ok(_) => {}
                    Err(_) => break Err("The research worker stopped.".into()),
                }
            };
            let _ = main.send(Input::JobDone(outcome));
        });
    }

    pub(super) fn finish_job(&mut self, outcome: Result<String, String>) {
        let Some(r) = self.scheduler.running.take() else { return };
        if Instant::now() >= r.deadline {
            self.deliver_job(r.id, r.occurrence, &r.destination, "The job reached its five-minute limit.", Status::Stopped, Some(Reason::TimeLimit));
        } else if r.ctl.cancelled() {
            self.save_job_status(r.id, r.occurrence, Status::Stopped, Some(Reason::Preempted));
        } else {
            match outcome {
                Ok(digest) => self.deliver_job(r.id, r.occurrence, &r.destination, &digest, Status::Sent, None),
                Err(e) => {
                    let (text, reason) = if e.starts_with("turn token budget reached") {
                        ("The job reached its model token budget. To raise it, set EZHARNESS_JOB_BUDGET_TOKENS.", Reason::TokenLimit)
                    } else {
                        ("The job could not finish its research.", Reason::Research)
                    };
                    self.deliver_job(r.id, r.occurrence, &r.destination, text, Status::Failed, Some(reason));
                }
            }
        }
        self.next_in_queue();
    }

    pub(super) fn finish_host_job(&mut self, result: HostResult) {
        let Some(r) = self.scheduler.running.take() else { return };
        // The runner is done (or shutdown already joined it): never leak the thread.
        #[cfg(target_os = "linux")]
        if let Some(h) = r.host {
            let _ = h.thread.join();
        }
        // Not by `r.ctl`: a script that ended just before it was stopped has something to say.
        if result.stopped {
            self.save_job_status(r.id, r.occurrence, Status::Stopped, Some(Reason::HostStopped));
        } else {
            match (result.report, result.failed) {
                (None, _) if self.scheduler.asked => {
                    self.deliver_message(r.id, r.occurrence, &r.destination, &format!("**Host job #{}**\n\nDone: it went well, and printed nothing.", r.id), Status::Sent, None);
                }
                // Nothing to say: no message.
                (None, _) => { self.save_job_status(r.id, r.occurrence, Status::Sent, None); }
                (Some(text), failed) => {
                    let (status, reason) = if failed { (Status::Failed, Some(Reason::HostJob)) } else { (Status::Sent, None) };
                    self.deliver_message(r.id, r.occurrence, &r.destination, &text, status, reason);
                }
            }
        }
        self.next_in_queue();
    }

    fn deliver_job(&mut self, id: u64, occurrence: i64, dest: &Destination, text: &str, sent_status: Status, reason: Option<Reason>) {
        self.deliver_message(id, occurrence, dest, &format!("**Scheduled research #{id}**\n\n{text}"), sent_status, reason);
    }

    fn deliver_message(&mut self, id: u64, occurrence: i64, dest: &Destination, message: &str, sent_status: Status, reason: Option<Reason>) {
        if !self.out.conn.ready || self.scheduler.account != dest.account || !self.allow.contains(&dest.owner) {
            self.save_job_status(id, occurrence, Status::Stopped, Some(Reason::ConnectionLost));
            return;
        }
        if self.save_job_status(id, occurrence, Status::Sending, None) {
            let req = self.send_private(dest, message);
            // It may land in a chat with a task going on.
            self.card_below(&dest.chat);
            self.scheduler.delivery = Some(Delivery { id, occurrence, req, deadline: Instant::now() + DELIVERY_LIMIT, sent_status, reason });
        }
    }

    /// Is the job still there? If it can't be saved, `tick_jobs` tries again, and
    /// the job counts as there: a full disk may be just what it wants to report.
    fn save_job_status(&mut self, id: u64, occurrence: i64, status: Status, reason: Option<Reason>) -> bool {
        match Store::new(&self.rt.paths).and_then(|s| s.status(id, occurrence, status, reason)) {
            Ok(changed) => {
                self.scheduler.unsaved.remove(&(id, occurrence));
                changed
            }
            Err(e) => {
                self.scheduler.unsaved.insert((id, occurrence), (status, reason));
                self.scheduler.remember_error(Some(e));
                true
            }
        }
    }

    pub(super) fn complete_delivery(&mut self, req: Option<u64>, sent: bool) {
        if let Some(d) = self.scheduler.delivery.as_ref()
            && req.is_none_or(|req| d.req == req)
        {
            let status = if sent { d.sent_status } else { Status::Failed };
            let reason = if sent { d.reason } else { Some(Reason::Delivery) };
            let (id, occurrence) = (d.id, d.occurrence);
            self.scheduler.delivery = None;
            self.save_job_status(id, occurrence, status, reason);
        }
    }
}

/// Text from a program, with the control and direction-changing characters taken out.
fn clean(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).chars()
        .filter_map(|c| match c {
            '\n' => Some(c),
            '\t' => Some(' '),
            c if c.is_control() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') => None,
            c => Some(c),
        }).collect()
}

/// Untrusted text made safe to post: cleaned, clipped, Markdown-escaped. Never given to a model.
fn plain(text: &str, shown: usize) -> String {
    render::escape(&render::clip(text.trim(), shown))
}

/// The last `max` characters. What went wrong comes at the end.
#[cfg(target_os = "linux")]
fn end(text: &str, max: usize) -> String {
    match text.chars().count().checked_sub(max) {
        None | Some(0) => text.into(),
        Some(over) => std::iter::once('…').chain(text.chars().skip(over + 1)).collect(),
    }
}

/// Where the agent can change files. All of ezharness's home counts: its
/// plugins keep things there, and so do its other workspaces.
#[cfg(target_os = "linux")]
fn agent_folders(rt: &crate::rt::Runtime) -> Vec<std::path::PathBuf> {
    let mut folders = rt.sandbox.agent_folders();
    folders.push(rt.paths.home.clone());
    folders
}

/// What runs outside the sandbox can't be where the agent could change it.
#[cfg(target_os = "linux")]
fn check_reach(interpreter: &str, script: &str, folders: &[std::path::PathBuf]) -> Result<(), String> {
    jobs::out_of_reach("interpreter", interpreter, folders)?;
    jobs::out_of_reach("script", script, folders)
}

/// Run an approved script again, from the file as it is now. Cancelling `cancel`
/// stops it: the runner kills and reaps the process group.
#[cfg(target_os = "linux")]
fn run_host_inner(id: u64, action: &HostAction, folders: &[std::path::PathBuf], cancel: &AtomicBool) -> HostResult {
    use sha2::{Digest, Sha256};
    // Fail closed on whatever was loaded from jobs.json before executing:
    // the same validation `HostAction::new` applies at approval time.
    if let Err(e) = action.validate() {
        return HostResult::failed(id, &format!("Failed: the stored job is not valid: {}", plain(&clean(e.as_bytes()), 300)));
    }
    // Again, as links and folders may have changed since it was approved.
    if let Err(e) = check_reach(&action.interpreter, &action.script, folders) {
        return HostResult::failed(id, &format!("Failed: it did not run. {}", plain(&clean(e.as_bytes()), 600)));
    }
    let Ok(digest) = action.digest() else { return HostResult::failed(id, "Failed: the stored digest is not valid.") };
    let bytes = match jobs::read_script(&action.script) {
        Ok(bytes) => bytes,
        Err(e) => return HostResult::failed(id, &format!("Failed: {}", plain(&clean(e.as_bytes()), 300))),
    };
    if Sha256::digest(&bytes).as_slice() != digest {
        return HostResult::failed(id, "Failed: script changed since you approved it. It did not run. Cancel the job and approve it again.");
    }
    let output = match crate::host_job::run(std::path::Path::new(&action.script), std::path::Path::new(&action.interpreter), &action.args, HOST_LIMIT, HOST_CAP, cancel) {
        Ok(output) => output,
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
            return HostResult { report: None, failed: false, stopped: true };
        }
        Err(e) => return HostResult::failed(id, &format!("Failed: {}", plain(&clean(e.to_string().as_bytes()), 300))),
    };
    if output.cancelled {
        return HostResult { report: None, failed: false, stopped: true };
    }
    let status = if output.timed_out {
        "timed out after 120 seconds and was stopped".to_string()
    } else {
        use std::os::unix::process::ExitStatusExt;
        match (output.status.code(), output.status.signal()) {
            (Some(code), _) => format!("exit status {code}"),
            (None, Some(signal)) => format!("killed by signal {signal}"),
            _ => "ended abnormally".into(),
        }
    };
    let failed = output.timed_out || !output.status.success();
    if !failed && output.stdout.is_empty() && output.stderr.is_empty() {
        return HostResult { report: None, failed: false, stopped: false };
    }
    let mut streams = [("stdout", clean(&output.stdout), output.stdout_truncated), ("stderr", clean(&output.stderr), output.stderr_truncated)];
    if failed {
        // Most likely that says why.
        streams.reverse();
    }
    let long = streams.each_ref().map(|(_, text, _)| text.trim().chars().count());
    let mut body = String::new();
    for (i, (name, text, cut)) in streams.iter().enumerate().filter(|(i, _)| long[*i] > 0) {
        // Half of the room each, and what the other one doesn't need.
        let room = (HOST_SHOWN / 2).max(HOST_SHOWN.saturating_sub(long[1 - i]));
        body += &format!("{name}{}:\n{}\n\n", if *cut || long[i] > room { " (the end of it, the rest is cut off)" } else { "" }, render::escape(&end(text.trim(), room)));
    }
    let text = format!("**Host job #{id}**\n\n{}: {status}.\n\n{}", if failed { "Failed" } else { "Done" }, body.trim_end());
    HostResult { report: Some(text), failed, stopped: false }
}

/// The tests' entry point: an uncancelled run (Linux), a plain failure message (elsewhere).
#[cfg(test)]
fn run_host(id: u64, action: &HostAction) -> HostResult {
    #[cfg(target_os = "linux")]
    { run_host_inner(id, action, &[], &AtomicBool::new(false)) }
    #[cfg(not(target_os = "linux"))]
    { let _ = action; HostResult::failed(id, "Failed: host jobs are only available on Linux.") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{Interval, Schedule};

    fn script(base: &std::path::Path, body: &str) -> HostAction {
        let path = base.join("job.sh");
        std::fs::write(&path, body).unwrap();
        HostAction::new("/bin/sh".into(), path.display().to_string(), vec![], body.as_bytes()).unwrap()
    }

    #[test]
    #[cfg(target_os = "linux")] // host jobs execute only through the Linux runner
    fn host_run_reports_changes_failures_and_stays_silent_on_success() {
        let (_, _, base) = crate::tools::tests::test_rt("host-run");
        let action = script(&base, "exit 0");
        let silent = run_host(1, &action);
        assert!(silent.report.is_none() && !silent.failed);
        std::fs::write(base.join("job.sh"), "echo changed").unwrap();
        let changed = run_host(1, &action);
        assert!(changed.failed && changed.report.unwrap().contains("script changed since you approved it"));
        std::fs::remove_file(base.join("job.sh")).unwrap();
        assert!(run_host(1, &action).failed);

        let action = script(&base, "printf 'ok\\033[31m \\342\\200\\256evil *x*\\n'; echo oops >&2; exit 3");
        let report = run_host(7, &action);
        let text = report.report.unwrap();
        assert!(report.failed && text.starts_with("**Host job #7**") && text.contains("exit status 3"), "{text}");
        assert!(text.contains("ok\\[31m evil \\*x\\*") && text.contains("oops") && !text.contains('\u{1b}') && !text.contains('\u{202e}'), "{text:?}");
        let action = script(&base, "echo fine");
        let ok = run_host(2, &action);
        assert!(!ok.failed && ok.report.unwrap().contains("exit status 0"));
        let action = script(&base, "head -c 20000 /dev/zero | tr '\\0' a");
        let long = run_host(3, &action).report.unwrap();
        assert!(long.chars().count() < 3200 && long.contains("cut off"), "{}", long.len());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")] // host jobs execute only through the Linux runner
    fn a_silent_host_run_sends_nothing_and_a_loud_one_waits_for_delivery() {
        let (rt, _, base) = crate::tools::tests::test_rt("host-finish");
        let (mut gw, _rx) = super::super::tests::gateway(rt, &base.join("connector"));
        let dest = Destination { account: "bot".into(), chat: "!room:x".into(), owner: "@alice:x".into() };
        let store = Store::new(&gw.rt.paths).unwrap();
        let action = script(&base, "exit 0");
        let schedule = Schedule::Interval { interval: Interval::new(100, 60).unwrap() };
        store.add_host(dest.clone(), schedule, action, 99).unwrap();
        let allow = [dest.owner.clone()];
        let (job, occurrence) = store.claim(100, 0, "bot", &allow).unwrap().unwrap();
        assert!(job.host.is_some());
        let ctl = Controls::new(crate::config::Mode::Auto);
        gw.scheduler.running = Some(Running { id: job.id, occurrence, destination: dest.clone(), ctl, deadline: Instant::now() + RUN_LIMIT, #[cfg(target_os = "linux")] host: None });
        gw.finish_host_job(HostResult { report: None, failed: false, stopped: false });
        assert!(gw.scheduler.running.is_none() && gw.scheduler.delivery.is_none());
        assert!(store.history(job.id, Some(&dest), 100).unwrap().contains("· sent"));

        // Output is sent through the private path: Sending until the connector confirms.
        let (job, occurrence) = store.claim(160, 0, "bot", &allow).unwrap().unwrap();
        gw.scheduler.account = "bot".into();
        gw.allow.push(dest.owner.clone());
        gw.out.conn.ready = true;
        gw.scheduler.running = Some(Running { id: job.id, occurrence, destination: dest.clone(), ctl: Controls::new(crate::config::Mode::Auto), deadline: Instant::now() + RUN_LIMIT, #[cfg(target_os = "linux")] host: None });
        gw.finish_host_job(HostResult { report: Some("**Host job #1**\n\nFailed: exit status 1.".into()), failed: true, stopped: false });
        let delivery = gw.scheduler.delivery.as_ref().unwrap();
        assert!(matches!(delivery.sent_status, Status::Failed) && delivery.reason.is_some());
        gw.complete_delivery(None, true);
        assert!(store.history(job.id, Some(&dest), 160).unwrap().contains("· failed"));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_stored_host_job_that_fails_validation_never_runs() {
        // What was approved is not what is stored: jobs.json is trusted, but the runner
        // still re-validates before executing and fails closed with a delivered message.
        let (rt, _, base) = crate::tools::tests::test_rt("host-tampered");
        let dest = Destination { account: "bot".into(), chat: "!room:x".into(), owner: "@alice:x".into() };
        let store = Store::new(&rt.paths).unwrap();
        let action = script(&base, &format!("echo ran > {}", base.join("ran").display()));
        let schedule = Schedule::Interval { interval: Interval::new(100, 60).unwrap() };
        store.add_host(dest.clone(), schedule, action, 99).unwrap();
        let file = jobs::file(&rt.paths, "jobs").unwrap();
        let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        state["jobs"][0]["host"]["script"] = "relative.sh".into();
        state["jobs"][0]["host"]["sha256"] = "abc".into();
        std::fs::write(&file, serde_json::to_string(&state).unwrap()).unwrap();

        // Loaded back exactly as a claim would hand it to the runner.
        let loaded = Store::new(&rt.paths).unwrap().claim(100, 0, "bot", &["@alice:x".to_string()]).unwrap().unwrap().0.host.unwrap();
        let result = run_host(1, &loaded);
        assert!(result.failed, "report={:?} failed={} stopped={}", result.report, result.failed, result.stopped);
        assert!(result.report.unwrap().contains("the stored job is not valid"), "tampered job must fail closed");
        assert!(!base.join("ran").exists(), "a tampered script must not run");

        // Each defect on its own also fails closed.
        for tamper in [
            ("interpreter", "sh"),
            ("script", "relative.sh"),
            ("sha256", "abc"),
        ] {
            let mut bad = script(&base, "echo ran");
            match tamper.0 {
                "interpreter" => bad.interpreter = tamper.1.into(),
                "script" => bad.script = tamper.1.into(),
                _ => bad.sha256 = tamper.1.into(),
            }
            let r = run_host(1, &bad);
            assert!(r.failed && r.report.unwrap_or_default().contains("the stored job is not valid"), "{tamper:?}");
        }
        let mut many = script(&base, "echo ran");
        many.args = vec!["a".to_string(); 17];
        assert!(run_host(1, &many).failed);
        let mut nul = script(&base, "echo ran");
        nul.args = vec!["a\u{0}b".into()];
        assert!(run_host(1, &nul).failed);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn cancelling_a_run_stops_the_script_and_records_it_stopped() {
        let (rt, _, base) = crate::tools::tests::test_rt("host-cancel");
        let (mut gw, rx) = super::super::tests::gateway(rt, &base.join("connector"));
        gw.scheduler.account = "bot".into();
        gw.allow.push("@alice:x".into());
        let dest = Destination { account: "bot".into(), chat: "!room:x".into(), owner: "@alice:x".into() };
        let pidfile = base.join("member.pid");
        // A group member ignoring TERM, recording its own PID.
        let body = format!("(trap '' TERM; echo $$ > {}; sleep 30) & echo ready; wait", pidfile.display());
        let action = script(&base, &body);
        let store = Store::new(&gw.rt.paths).unwrap();
        let schedule = Schedule::Interval { interval: Interval::new(100, 60).unwrap() };
        store.add_host(dest.clone(), schedule, action, 99).unwrap();
        let (job, occurrence) = store.claim(100, 0, "bot", &["@alice:x".to_string()]).unwrap().unwrap();
        gw.start_job(job, occurrence);
        // Wait until the script is really running, then cancel it through the scheduler.
        let started = Instant::now() + Duration::from_secs(5);
        while !pidfile.exists() && Instant::now() < started { std::thread::sleep(Duration::from_millis(10)); }
        assert!(pidfile.exists(), "the script never started");
        gw.scheduler.interrupt();
        let begun = Instant::now();
        let mut result = None;
        while Instant::now() - begun < Duration::from_secs(10) {
            match rx.try_recv() {
                Ok(Input::HostJobDone(r)) => { result = Some(r); break; }
                Ok(_) => {}
                Err(std::sync::mpsc::TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(10)),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            }
        }
        let took = begun.elapsed();
        let r = result.expect("the cancelled run never reported back");
        assert!(took < Duration::from_secs(5), "cancel took {took:?}");
        assert!(r.stopped && !r.failed && r.report.is_none(), "report={:?} failed={} stopped={}", r.report, r.failed, r.stopped);
        gw.finish_host_job(r);
        assert!(store.history(1, Some(&dest), 100).unwrap().contains("stopped"), "cancelled run must be recorded stopped");
        let member: i32 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
        let gone = (0..200).any(|_| {
            let dead = unsafe { libc::kill(member, 0) } < 0 || std::fs::read_to_string(format!("/proc/{member}/stat")).map(|s| s.contains(") Z")).unwrap_or(true);
            if !dead { std::thread::sleep(Duration::from_millis(25)); }
            dead
        });
        assert!(gone, "group member {member} survived the cancel");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")] // host jobs execute only through the Linux runner
    fn host_command_needs_the_verified_owner_chat_and_describes_the_job() {
        let (rt, _, base) = crate::tools::tests::test_rt("host-command");
        let (mut gw, _rx) = super::super::tests::gateway(rt, &base.join("connector"));
        gw.scheduler.account = "bot".into();
        let file = script(&base, "echo hi").script;
        let store = Store::new(&gw.rt.paths).unwrap();
        let line = format!("host every 30m /bin/sh {file} one");
        // Encrypted, but not verified as the owner's: nothing is stored.
        gw.job_command("!room:x", "@alice:x", true, &line);
        gw.job_command("!room:x", "@alice:x", false, &line);
        assert!(store.list(None, 0).unwrap().contains("No scheduled jobs"));
        gw.out.private.insert("!room:x".into(), "@alice:x".into());
        gw.job_command("!room:x", "@alice:x", true, "host every 30m /bin/sh relative.sh");
        gw.job_command("!room:x", "@alice:x", true, "host every 30m /bin/sh /nonexistent/x.sh");
        gw.job_command("!room:x", "@alice:x", true, &format!("host every 30m {file} {file}"));
        assert!(store.list(None, 0).unwrap().contains("No scheduled jobs"));
        gw.job_command("!room:x", "@alice:x", true, &line);
        let list = store.list(None, jobs::now()).unwrap();
        assert!(list.contains("host: job.sh"), "{list}");
        gw.job_command("!room:x", "@alice:x", true, "cancel 1");
        assert!(store.list(None, 0).unwrap().contains("No scheduled jobs"));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")] // host jobs execute only through the Linux runner
    fn a_host_job_never_uses_what_the_agent_can_change() {
        use std::os::unix::fs::symlink;
        let (rt, _, base) = crate::tools::tests::test_rt("host-reach-run");
        let (mut gw, rx) = super::super::tests::gateway(rt, &base.join("connector"));
        gw.scheduler.account = "bot".into();
        gw.out.private.insert("!room:x".into(), "@alice:x".into());
        let ran = base.join("ran");
        let file = script(&base, &format!("echo ran > {}", ran.display())).script;
        let ws = gw.rt.paths.root.clone();
        symlink("/bin/sh", ws.join("sh")).unwrap();
        for d in [&ws, &gw.rt.paths.home, &gw.rt.paths.scratch()] { std::fs::copy(&file, d.join("job.sh")).unwrap(); }
        let store = Store::new(&gw.rt.paths).unwrap();
        let bad = [
            format!("{} {file}", ws.join("sh").display()),
            format!("/bin/sh {}", ws.join("job.sh").display()),
            format!("/bin/sh {}", gw.rt.paths.home.join("job.sh").display()),
            format!("/bin/sh {}", gw.rt.paths.scratch().join("job.sh").display()),
        ];
        for line in bad {
            gw.job_command("!room:x", "@alice:x", true, &format!("host every 30m {line}"));
            assert!(store.list(None, 0).unwrap().contains("No scheduled jobs"), "{line}");
        }

        // Fine when it's approved, and later a link that the agent can replace.
        let shell = base.join("sh");
        symlink("/bin/sh", &shell).unwrap();
        gw.job_command("!room:x", "@alice:x", true, &format!("host every 1m {} {file}", shell.display()));
        let run = |gw: &mut Gateway, now: i64| {
            let (job, occurrence) = store.claim(now, 0, "bot", &["@alice:x".to_string()]).unwrap().unwrap();
            let id = job.id;
            gw.start_job(job, occurrence);
            let r = loop {
                if let Input::HostJobDone(r) = rx.recv_timeout(Duration::from_secs(10)).unwrap() { break r; }
            };
            gw.scheduler.running = None;
            store.status(id, occurrence, Status::Sent, None).unwrap();
            r
        };
        let now = jobs::now();
        assert!(run(&mut gw, now + 60).report.is_none() && ran.exists(), "it runs as approved");
        std::fs::remove_file(&ran).unwrap();
        std::fs::remove_file(&shell).unwrap();
        symlink(ws.join("sh"), &shell).unwrap();
        let r = run(&mut gw, now + 120);
        assert!(r.failed && r.report.unwrap().contains("The agent can change files there"));
        assert!(!ran.exists(), "it must not run");
        std::fs::remove_dir_all(base).unwrap();
    }

    /// A gateway that's connected, with a host job of this script that's due every minute from 100.
    #[cfg(target_os = "linux")]
    fn with_host_job(tag: &str, body: &str) -> (Gateway, mpsc::Receiver<Input>, Store, Destination, std::path::PathBuf) {
        let (rt, _, base) = crate::tools::tests::test_rt(tag);
        let (mut gw, rx) = super::super::tests::gateway(rt, &base.join("connector"));
        let dest = Destination { account: "bot".into(), chat: "!room:x".into(), owner: "@alice:x".into() };
        gw.scheduler.enabled = true;
        gw.scheduler.account = "bot".into();
        gw.allow = vec![dest.owner.clone()];
        gw.out.conn.ready = true;
        let store = Store::new(&gw.rt.paths).unwrap();
        store.add_host(dest.clone(), Schedule::Interval { interval: Interval::new(100, 60).unwrap() }, script(&base, body), 99).unwrap();
        (gw, rx, store, dest, base)
    }

    #[cfg(target_os = "linux")]
    fn claimed(gw: &mut Gateway, store: &Store, now: i64) {
        let (job, occurrence) = store.claim(now, 0, "bot", &gw.allow).unwrap().unwrap();
        gw.scheduler.running = Some(Running { id: job.id, occurrence, destination: job.destination, ctl: Controls::new(crate::config::Mode::Auto), deadline: Instant::now() + RUN_LIMIT, host: None });
    }

    #[test]
    #[cfg(target_os = "linux")] // host jobs execute only through the Linux runner
    fn a_failed_host_job_shows_the_end_of_both_streams_with_stderr_first() {
        let (_, _, base) = crate::tools::tests::test_rt("host-output");
        let noise = "head -c 20000 /dev/zero | tr '\\0'";
        let r = run_host(1, &script(&base, &format!("{noise} a; echo last step; {noise} b >&2; echo THE CAUSE >&2; exit 1")));
        let text = r.report.unwrap();
        let (err, out) = (text.find("THE CAUSE").expect(&text), text.find("last step").expect(&text));
        assert!(r.failed && err < out && text.matches("cut off").count() == 2 && text.chars().count() < 3_300, "{text}");
        // A short one leaves its room to the other.
        let r = run_host(1, &script(&base, &format!("{noise} a; echo oops >&2; exit 1")));
        let text = r.report.unwrap();
        assert!(text.contains("stderr:\noops") && text.matches('a').count() > 2_900, "{text}");
        assert_eq!((end("abc", 3), end("abcd", 3)), ("abc".into(), "…cd".into()));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_host_script_finds_the_files_next_to_it() {
        let (_, _, base) = crate::tools::tests::test_rt("host-beside");
        for (interpreter, name, body, helper, text) in [
            ("sh", "a.sh", "echo \"$0\"; . \"$(dirname \"$0\")/helper.sh\"", "helper.sh", "echo from the helper"),
            ("python3", "a.py", "import helper; print(__file__)", "helper.py", "print('from the helper')"),
            ("node", "a.js", "require('./helper'); console.log(__filename)", "helper.js", "console.log('from the helper')"),
        ] {
            let Some(program) = crate::sandbox::program(interpreter) else {
                eprintln!("skipping {interpreter}: it isn't here");
                continue;
            };
            let path = base.join(name);
            std::fs::write(&path, body).unwrap();
            std::fs::write(base.join(helper), text).unwrap();
            let action = HostAction::new(program.display().to_string(), path.display().to_string(), vec![], body.as_bytes()).unwrap();
            let r = run_host(1, &action);
            let text = r.report.unwrap();
            assert!(!r.failed && text.contains("from the helper") && text.contains(&render::escape(&path.display().to_string())), "{interpreter}: {text}");
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_crashed_runner_is_reported_and_a_stopped_script_is_not_called_research() {
        let (mut gw, _rx, store, dest, base) = with_host_job("host-crash", "exit 0");
        claimed(&mut gw, &store, 100);
        gw.finish_host_job(HostResult::panic(1));
        assert!(matches!(gw.scheduler.delivery.as_ref().expect("the owner hears about it").sent_status, Status::Failed));
        gw.complete_delivery(None, true);
        claimed(&mut gw, &store, 160);
        gw.finish_host_job(HostResult { report: None, failed: false, stopped: true });
        assert!(gw.scheduler.delivery.is_none());
        let history = store.history(1, Some(&dest), 160).unwrap();
        assert!(history.contains("· failed · host script failed") && history.contains("· stopped · host script stopped") && !history.contains("research cancelled"), "{history}");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn how_a_run_ended_is_saved_later_if_it_cant_be_now() {
        let (mut gw, _rx, store, dest, base) = with_host_job("host-unsaved", "exit 0");
        claimed(&mut gw, &store, 100);
        let file = jobs::file(&gw.rt.paths, "jobs").unwrap();
        let good = std::fs::read(&file).unwrap();
        std::fs::write(&file, "not JSON").unwrap();
        gw.finish_host_job(HostResult::failed(1, "Failed: the disk is full."));
        assert!(gw.scheduler.delivery.is_some(), "the message goes out all the same");
        gw.complete_delivery(None, true);
        // Not connected, so that it only saves, and starts nothing.
        gw.out.conn.ready = false;
        gw.tick_jobs();
        assert_eq!(gw.scheduler.unsaved.len(), 1, "still not saved");
        std::fs::write(&file, good).unwrap();
        assert!(store.claim(160, 0, "bot", &gw.allow).unwrap().is_none(), "the store says it's running");
        gw.scheduler.next_poll = None;
        gw.tick_jobs();
        assert!(gw.scheduler.unsaved.is_empty() && store.history(1, Some(&dest), 160).unwrap().contains("· failed"));
        assert!(store.claim(160, 0, "bot", &gw.allow).unwrap().is_some(), "it runs again");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_host_job_runs_again_soon_after_a_restart() {
        let (mut gw, _rx, store, dest, base) = with_host_job("host-restart", "sleep 30");
        let (job, occurrence) = store.claim(100, 0, "bot", &gw.allow).unwrap().unwrap();
        gw.start_job(job, occurrence);
        gw.shutdown_jobs();
        assert!(store.history(1, Some(&dest), 100).unwrap().contains("· stopped · host script stopped"));
        // The next gateway comes online at 150.
        assert_eq!(store.claim(160, 150, "bot", &gw.allow).unwrap().expect("it doesn't wait").1, 160);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn jobs_move_only_to_the_verified_owners_chat() {
        let (rt, _, base) = crate::tools::tests::test_rt("jobs-move-chat");
        let (mut gw, _rx) = super::super::tests::gateway(rt, &base.join("connector"));
        gw.scheduler.account = "bot".into();
        let me = "@alice:x";
        let old = Destination { account: "bot".into(), chat: "!room:x".into(), owner: me.into() };
        let new = Destination { chat: "!alerts:x".into(), ..old.clone() };
        let paths = gw.rt.paths.clone();
        let store = Store::new(&paths).unwrap();
        let now = jobs::now();
        store.add(old.clone(), jobs::Daily::parse("07:00", "+08:00").unwrap(), "news", now).unwrap();
        reminders::add(&paths, old.clone(), "Go to the bank", now + 3_600, None, now).unwrap();
        // Private, but not verified as the owner's: it only has its own.
        for line in ["move 1", "move r1", "move all", "cancel 1", "delete r1", "pause 1"] {
            gw.job_command(&new.chat, me, true, line);
        }
        assert!(store.list(&old, now).unwrap().contains("Next scheduled: 20") && reminders::list(&paths, &old).unwrap().len() == 1);

        gw.out.private.insert(new.chat.clone(), me.into());
        // One that's running replies in the new chat too.
        let ctl = Controls::new(crate::config::Mode::Auto);
        gw.scheduler.running = Some(Running { id: 1, occurrence: now, destination: old.clone(), ctl, deadline: Instant::now() + RUN_LIMIT, #[cfg(target_os = "linux")] host: None });
        gw.job_command(&new.chat, me, true, "move 1");
        assert_eq!(gw.scheduler.running.take().unwrap().destination, new);
        assert!(store.list(&new, now).unwrap().contains("news"));
        assert_eq!(reminders::list(&paths, &old).unwrap().len(), 1, "only the job was asked for");
        gw.job_command(&new.chat, me, true, "move all");
        assert_eq!(reminders::list(&paths, &new).unwrap().len(), 1);
        gw.job_command(&new.chat, me, true, "pause 1");
        assert!(store.list(&new, now).unwrap().contains("paused"));
        gw.job_command(&new.chat, me, true, "delete 1");
        gw.job_command(&new.chat, me, true, "delete r1");
        assert!(store.list(None, now).unwrap().contains("No scheduled jobs") && reminders::list(&paths, None).unwrap().is_empty());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn the_user_runs_a_job_now_and_hears_that_it_went_well() {
        let (mut gw, rx, store, dest, base) = with_host_job("host-now", "exit 0");
        let mut other = dest.clone();
        other.chat = "!elsewhere:x".into();
        assert!(gw.run_now(&other, "1").unwrap_err().contains("No scheduled job #1"));
        for _ in 0..2 {
            gw.job_command(&dest.chat, &dest.owner, true, "run 1");
            assert!(gw.scheduler.running.is_some() && gw.run_now(&dest, "1").unwrap_err().contains("Another job is running"));
            let r = loop {
                if let Input::HostJobDone(r) = rx.recv_timeout(Duration::from_secs(10)).unwrap() { break r; }
            };
            gw.finish_host_job(r);
            assert!(gw.scheduler.delivery.is_some(), "it says so, as the user asked");
            gw.complete_delivery(None, true);
        }
        let now = jobs::now();
        assert_eq!(store.history(1, Some(&dest), now).unwrap().matches("· sent").count(), 2);
        // Its schedule goes on, and then it's silent again.
        let (job, occurrence) = store.claim(now + 120, 0, "bot", &gw.allow).unwrap().unwrap();
        assert_eq!((occurrence - 100) % 60, 0);
        assert!(store.claim_now(1, Whose::Here(&dest), now + 121).err().unwrap().contains("may still be running"));
        gw.start_job(job, occurrence);
        gw.finish_host_job(HostResult { report: None, failed: false, stopped: false });
        assert!(gw.scheduler.delivery.is_none());
        std::fs::remove_dir_all(base).unwrap();
    }
}
