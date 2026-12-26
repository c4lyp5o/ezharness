//! Run one scheduled research turn when the gateway has no chat work.
use super::{Gateway, Input, log, render};
use crate::jobs::{self, Destination, Job, Reason, Status, Store};
use crate::llm::{self, Ev};
use crate::rt::Controls;
use crate::reminders;
use std::collections::HashMap;
use std::sync::{atomic::Ordering, mpsc};
use std::time::{Duration, Instant};

const RUN_LIMIT: Duration = Duration::from_secs(300);
const DELIVERY_LIMIT: Duration = Duration::from_secs(35);
const RETRY: Duration = Duration::from_secs(300);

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
        self.running = Some(Running { id: 1, occurrence: 0, destination, ctl: ctl.clone(), deadline: Instant::now() + RUN_LIMIT });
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
                "history" => store.history(jobs::job_id(arg)?, Some(&dest), now),
                "cancel" => match reminders::id(arg) {
                    Some(id) => reminders::cancel(&self.rt.paths, id, Some(&dest)),
                    None => store.cancel(jobs::job_id(arg)?, Some(&dest)),
                },
                _ => Err("Use `!jobs add HH:MM +HH:MM research prompt` or `!jobs history ID` or `!jobs cancel ID`.".into()),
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
        let (tx, rx) = mpsc::channel();
        let ctl = match llm::spawn_research(self.rt.clone(), self.cfg.clone(), &job.prompt, tx) {
            Ok(ctl) => ctl,
            Err(e) => {
                self.deliver_job(job.id, occurrence, &job.destination, &e, Status::Failed, Some(Reason::Research));
                return;
            }
        };
        self.scheduler.running = Some(Running { id: job.id, occurrence, destination: job.destination, ctl, deadline: Instant::now() + RUN_LIMIT });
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

    fn deliver_job(&mut self, id: u64, occurrence: i64, dest: &Destination, text: &str, sent_status: Status, reason: Option<Reason>) {
        if !self.out.conn.ready || self.scheduler.account != dest.account || !self.allow.contains(&dest.owner) {
            self.save_job_status(id, occurrence, Status::Stopped, Some(Reason::ConnectionLost));
            return;
        }
        if self.save_job_status(id, occurrence, Status::Sending, None) {
            let req = self.send_private(dest, &format!("**Scheduled research #{id}**\n\n{text}"));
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
