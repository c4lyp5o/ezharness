//! Run one scheduled research turn when the gateway has no chat work.
use super::{Gateway, Input, log, render};
use crate::jobs::{self, Destination, HostAction, Job, Reason, Status, Store};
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
    pub stopped: bool,
}

impl HostResult {
    fn failed(id: u64, what: &str) -> Self {
        Self { report: Some(format!("**Host job #{id}**\n\n{what}")), failed: true, stopped: false }
    }
    fn panic(id: u64) -> Self {
        Self::failed(id, "Failed: the runner stopped unexpectedly.")
            .also(|r| r.stopped = true)
    }
}

trait Also: Sized {
    fn also(self, f: impl FnOnce(&mut Self)) -> Self { let mut this = self; f(&mut this); this }
}
impl<T> Also for T {}

#[derive(Default)]
pub(super) struct Scheduler {
    pub(super) enabled: bool,
    account: String,
    online_since: i64,
    next_poll: Option<Instant>,
    running: Option<Running>,
    delivery: Option<Delivery>,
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
    fn stop_and_join(self) {
        self.cancel.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !self.done.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if self.done.load(Ordering::SeqCst) {
            let _ = self.thread.join();
        }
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

    /// Shutdown: stop a running host script and give its runner a short bound
    /// to kill and reap the process group, so the gateway cannot leave an
    /// orphan behind. Taking the handle leaves `finish_host_job` nothing to
    /// join, and its late result lands with no run recorded.
    #[cfg(target_os = "linux")]
    pub(super) fn shutdown_host(&mut self) {
        if let Some(h) = self.running.as_mut().and_then(|r| r.host.take()) {
            h.stop_and_join();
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
        let action = || -> Result<String, String> {
            let store = Store::new(&self.rt.paths)?;
            let now = jobs::now();
            if args.is_empty() || args == "list" {
                let reminders = reminders::list(&self.rt.paths, Some(&dest))?;
                let reminders = if reminders.is_empty() { String::new() } else { format!("🔔 **Reminders**\n\n{}\n\n", reminders.iter().map(|r| render::escape(r)).collect::<Vec<_>>().join("\n\n")) };
                return store.list(Some(&dest), now).map(|s| format!("{reminders}🔬 **Daily research**\n\n{s}\n\n`!jobs add 07:00 +08:00 research prompt` · `!jobs history ID` · `!jobs cancel ID`"));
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
                        let bytes = jobs::read_script(&req.script)?;
                        let action = HostAction::new(req.interpreter, req.script, req.args, &bytes)?;
                        let id = store.add_host(dest.clone(), req.schedule, action.clone(), now)?;
                        Ok::<_, String>(format!(
                            "✅ **Host job #{id} scheduled.**\n\n⚠️ It runs **outside the sandbox, on this computer, with your user's rights**, and posts here only when it prints something, fails or times out (120 seconds). The interpreter and anything the script calls are not pinned, only the script bytes.\n\nInterpreter: {}\nScript: {}\nArguments: {}\nSHA-256: `{}…` (it runs only while the file is unchanged)\nSchedule: {}\n\n`!jobs cancel {id}` removes it",
                            render::code(&action.interpreter), render::code(&action.script),
                            if action.args.is_empty() { "none".into() } else { action.args.iter().map(|a| render::code(a)).collect::<Vec<_>>().join(" ") },
                            &action.sha256[..12], req.schedule.describe(now)))
                    };
                    add().map_err(|e| format!("❌ **Not scheduled.** {}\n\nFor example: `!jobs host every 30m /usr/bin/python3 /home/me/check.py`", render::escape(&e)))
                }
                "history" => store.history(jobs::job_id(arg)?, Some(&dest), now),
                "cancel" => match reminders::id(arg) {
                    Some(id) => reminders::cancel(&self.rt.paths, id, Some(&dest)),
                    None => store.cancel(jobs::job_id(arg)?, Some(&dest)),
                },
                _ => Err("Use `!jobs add HH:MM +HH:MM research prompt`, `!jobs host every 30m INTERPRETER SCRIPT`, `!jobs history ID` or `!jobs cancel ID`.".into()),
            }
        };
        let text = action().unwrap_or_else(|e| e);
        self.scheduler.next_poll = None;
        self.send_private(&dest, &text);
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

    pub(super) fn tick_jobs(&mut self) {
        if !self.scheduler.enabled {
            return;
        }
        let now = Instant::now();
        if self.scheduler.delivery.as_ref().is_some_and(|d| now >= d.deadline) {
            self.complete_delivery(None, false);
        }
        let running = self.scheduler.running.as_ref();
        if running.is_some_and(|r| now >= r.deadline) {
            self.scheduler.interrupt();
        }
        if self.scheduler.next_poll.is_some_and(|t| now < t) {
            return;
        }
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
        if let Some(action) = job.host.clone() {
            // Owner-approved program, not a model turn. Its output goes to nobody but the owner.
            let ctl = Controls::new(crate::config::Mode::Auto);
            let id = job.id;
            #[cfg(target_os = "linux")]
            let host = {
                let cancel = Arc::new(AtomicBool::new(false));
                let done = Arc::new(AtomicBool::new(false));
                let (run_flag, finished) = (cancel.clone(), done.clone());
                let main = self.tx.clone();
                let thread = std::thread::spawn(move || {
                    // A panic must still end the run, or the one-job-at-a-time slot stays taken.
                    let result = std::panic::catch_unwind(|| run_host_1(id, &action, &run_flag))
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
        if result.stopped || r.ctl.cancelled() || Instant::now() >= r.deadline {
            self.save_job_status(r.id, r.occurrence, Status::Stopped, Some(Reason::Preempted));
        } else {
            match (result.report, result.failed) {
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

    fn save_job_status(&mut self, id: u64, occurrence: i64, status: Status, reason: Option<Reason>) -> bool {
        match Store::new(&self.rt.paths).and_then(|s| s.status(id, occurrence, status, reason)) {
            Ok(changed) => changed,
            Err(e) => { self.scheduler.remember_error(Some(e)); false }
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

/// Runs one approved script from the file as it is now. Cancelling `cancel`
/// stops it: the runner kills and reaps the process group.
#[cfg(target_os = "linux")]
fn run_host_1(id: u64, action: &HostAction, cancel: &AtomicBool) -> HostResult {
    run_host_inner(id, action, cancel)
}

/// Off Linux there is no runner; reached only if a host job is claimed there,
/// which `Store::claim` and the `!jobs host` gate both prevent.
#[cfg(not(target_os = "linux"))]
fn run_host_1(id: u64, action: &HostAction, cancel: &AtomicBool) -> HostResult {
    let _ = (action, cancel);
    HostResult::failed(id, "Failed: host jobs are only available on Linux.")
}

/// Run an approved script again, from the file as it is now.
#[cfg(target_os = "linux")]
fn run_host_inner(id: u64, action: &HostAction, cancel: &AtomicBool) -> HostResult {
    use sha2::{Digest, Sha256};
    // Fail closed on whatever was loaded from jobs.json before executing:
    // the same validation `HostAction::new` applies at approval time.
    if let Err(e) = action.validate() {
        return HostResult::failed(id, &format!("Failed: the stored job is not valid: {}", plain(&clean(e.as_bytes()), 300)));
    }
    let Ok(digest) = action.digest() else { return HostResult::failed(id, "Failed: the stored digest is not valid.") };
    let bytes = match jobs::read_script(&action.script) {
        Ok(bytes) => bytes,
        Err(e) => return HostResult::failed(id, &format!("Failed: {}", plain(&clean(e.as_bytes()), 300))),
    };
    if Sha256::digest(&bytes).as_slice() != digest {
        return HostResult::failed(id, "Failed: script changed since you approved it. It did not run. Cancel the job and approve it again.");
    }
    let output = match crate::host_job::run(&bytes, &digest, std::path::Path::new(&action.interpreter), &action.args, HOST_LIMIT, HOST_CAP, cancel) {
        Ok(output) => output,
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
            return HostResult { report: None, failed: false, stopped: true };
        }
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return HostResult::failed(id, "Failed: script changed since you approved it. It did not run."),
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
    let mut body = String::new();
    for (name, bytes, cut) in [("stdout", &output.stdout, output.stdout_truncated), ("stderr", &output.stderr, output.stderr_truncated)] {
        if !bytes.is_empty() {
            body += &format!("\n{name}{}:\n{}\n", if cut { " (cut off)" } else { "" }, clean(bytes).trim());
        }
    }
    let text = format!("**Host job #{id}**\n\n{}: {status}.\n\n{}", if failed { "Failed" } else { "Done" }, plain(&body, HOST_SHOWN));
    HostResult { report: Some(text), failed, stopped: false }
}

/// The tests' entry point: an uncancelled run (Linux), a plain failure message (elsewhere).
#[cfg(test)]
fn run_host(id: u64, action: &HostAction) -> HostResult {
    #[cfg(target_os = "linux")]
    { run_host_inner(id, action, &AtomicBool::new(false)) }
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
        assert!(store.list(None, 0).unwrap().contains("No scheduled jobs"));
        gw.job_command("!room:x", "@alice:x", true, &line);
        let list = store.list(None, jobs::now()).unwrap();
        assert!(list.contains("host: job.sh"), "{list}");
        gw.job_command("!room:x", "@alice:x", true, "cancel 1");
        assert!(store.list(None, 0).unwrap().contains("No scheduled jobs"));
        std::fs::remove_dir_all(base).unwrap();
    }
}
