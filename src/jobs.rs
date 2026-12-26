//! Daily research schedules shared by the gateway and the terminal.
use crate::os::Real;
use crate::paths::Paths;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use crate::os::OpenOptionsExt;
use std::path::{Path, PathBuf};

const DAY: i64 = 86_400;
pub const GRACE: i64 = 15 * 60;
/// How late a job may start when the bot was busy: a task can take hours.
const LATE: i64 = 6 * 3600;
const MAX_JOBS: usize = 16;
const HISTORY: usize = 7;

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct Daily {
    minute: u16,
    offset: i16,
}

impl Daily {
    pub fn parse(time: &str, offset: &str) -> Result<Self, String> {
        fn minutes(s: &str) -> Option<u16> {
            let (h, m) = s.split_once(':')?;
            if h.len() != 2 || m.len() != 2 || !h.bytes().chain(m.bytes()).all(|b| b.is_ascii_digit()) {
                return None;
            }
            let (h, m) = (h.parse::<u16>().ok()?, m.parse::<u16>().ok()?);
            (h < 24 && m < 60).then_some(h * 60 + m)
        }
        let minute = minutes(time).ok_or("Use a 24-hour time like 07:00.")?;
        let offset = match offset.as_bytes().first() {
            Some(b'+') => minutes(&offset[1..]).map(|n| n as i16),
            Some(b'-') => minutes(&offset[1..]).map(|n| -(n as i16)),
            _ => None,
        }.filter(|n| (-12 * 60..=14 * 60).contains(n)).ok_or("Use a fixed UTC offset like +08:00.")?;
        Ok(Self { minute, offset })
    }

    fn latest(self, now: i64) -> i64 {
        let shift = 60 * (i64::from(self.minute) - i64::from(self.offset));
        (now - shift).div_euclid(DAY) * DAY + shift
    }

    /// Every day at this time where the user lives.
    pub fn local(at: i64) -> Self {
        let t = crate::session::local(at as u64);
        let minute = (t.hour * 60 + t.min) as u16;
        // The time of day there, less that of UTC.
        let offset = (i64::from(minute) - at.div_euclid(60).rem_euclid(1440) + 720).rem_euclid(1440) - 720;
        Self { minute, offset: offset as i16 }
    }

    /// When it runs next.
    pub fn next(self, now: i64) -> String {
        self.timestamp(self.latest(now) + DAY)
    }

    fn timestamp(self, at: i64) -> String {
        let local = at.saturating_add(i64::from(self.offset) * 60) as libc::time_t;
        let mut date = std::mem::MaybeUninit::<libc::tm>::uninit();
        // SAFETY: the time value and output storage live for the entire call.
        if unsafe { crate::os::gmtime_r(&local, date.as_mut_ptr()) }.is_null() {
            return self.label();
        }
        // SAFETY: gmtime_r initialized the output on success.
        let date = unsafe { date.assume_init() };
        format!("{:04}-{:02}-{:02} {}", date.tm_year + 1900, date.tm_mon + 1, date.tm_mday, self.label())
    }

    fn label(self) -> String {
        let sign = if self.offset < 0 { '-' } else { '+' };
        let tz = self.offset.unsigned_abs();
        format!("{:02}:{:02} UTC{sign}{:02}:{:02}", self.minute / 60, self.minute % 60, tz / 60, tz % 60)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Destination {
    pub account: String,
    pub chat: String,
    pub owner: String,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub enum Status { Running, Sending, Sent, Failed, Stopped, Skipped }

#[derive(Clone, Copy, Deserialize, Serialize)]
pub enum Reason {
    Offline,
    WindowElapsed,
    Research,
    TokenLimit,
    TimeLimit,
    Preempted,
    Delivery,
    ConnectionLost,
}

impl Reason {
    fn label(self) -> &'static str {
        match self {
            Self::Offline => "connector became ready after the scheduled time",
            Self::WindowElapsed => "start window elapsed",
            Self::Research => "research did not produce a digest",
            Self::TokenLimit => "model token budget reached",
            Self::TimeLimit => "research time limit reached",
            Self::Preempted => "research cancelled",
            Self::Delivery => "private delivery failed or could not be confirmed",
            Self::ConnectionLost => "connector unavailable or destination no longer allowed",
        }
    }
}

impl Status {
    fn label(self, age: i64) -> &'static str {
        match self {
            Self::Running | Self::Sending if age > GRACE => "interrupted",
            Self::Running => "running",
            Self::Sending => "sending",
            Self::Sent => "sent",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Job {
    pub id: u64,
    pub destination: Destination,
    pub prompt: String,
    daily: Daily,
    created: i64,
    last: Option<Run>,
    #[serde(default)]
    history: Vec<Run>,
}

impl Job {
    fn runs(&self) -> Vec<&Run> {
        let mut runs: Vec<_> = self.last.iter().chain(&self.history).collect();
        runs.sort_by_key(|run| std::cmp::Reverse(run.occurrence));
        runs.truncate(HISTORY);
        runs
    }

    fn push_history(&mut self, run: Run) {
        self.history.push(run);
        self.history.sort_by_key(|run| std::cmp::Reverse(run.occurrence));
        self.history.truncate(HISTORY);
    }

    fn pending(&self, occurrence: i64) -> bool {
        occurrence > self.created && self.last.iter().chain(&self.history).all(|r| occurrence > r.occurrence)
    }

    fn run_label(&self, run: &Run, now: i64) -> String {
        let status = run.status.label(now - run.occurrence);
        let reason = run.reason.map(Reason::label).or_else(|| {
            (status == "interrupted").then_some("gateway exited before confirming completion")
        });
        let due = self.daily.timestamp(run.occurrence);
        match reason {
            Some(reason) => format!("{due} · {status} · {reason}"),
            None => format!("{due} · {status}"),
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Run {
    occurrence: i64,
    status: Status,
    #[serde(default)]
    reason: Option<Reason>,
}

#[derive(Default, Deserialize, Serialize)]
struct Jobs {
    next_id: u64,
    jobs: Vec<Job>,
}

/// A file in the workspace's folder in the ezharness home, out of the agent's
/// reach (see `paths::place`).
pub fn file(paths: &Paths, what: &str) -> Result<PathBuf, String> {
    let home = paths.home.real().map_err(|e| format!("Can't open the ezharness home: {e}"))?;
    let root = paths.root.real().map_err(|e| format!("Can't open the workspace: {e}"))?;
    if home.starts_with(&root) {
        return Err("Jobs need an ezharness home outside the workspace.".into());
    }
    Ok(paths.state.join(format!("{what}.json")))
}

/// Change what's in a file, if `change` says that it did.
pub fn update<S: Default + Serialize + serde::de::DeserializeOwned, T>(file: &Path, change: impl FnOnce(&mut S) -> Result<(T, bool), String>) -> Result<T, String> {
    let access = || {
        OpenOptions::new().read(true).custom_flags(crate::os::O_NOFOLLOW | crate::os::O_NONBLOCK).open(file)
    };
    let load = || -> io::Result<S> {
        match access() {
            Ok(f) if f.metadata()?.is_file() => Ok(serde_json::from_reader(f.take(256 * 1024))?),
            Ok(_) => Err(io::Error::other("job store is not a regular file")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(S::default()),
            Err(e) => Err(e),
        }
    };
    let disk_error = |e| format!("Can't access scheduled jobs: {e}");
    let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false)
        .mode(0o600).custom_flags(crate::os::O_NOFOLLOW | crate::os::O_NONBLOCK)
        .open(file.with_extension("lock")).map_err(disk_error)?;
    if !lock.metadata().map_err(disk_error)?.is_file() {
        return Err("The jobs lock is not a regular file.".into());
    }
    lock.lock().map_err(disk_error)?;
    let mut state = load().map_err(disk_error)?;
    let (result, changed) = change(&mut state)?;
    if changed {
        let tmp = file.with_extension("new");
        match fs::remove_file(&tmp) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(disk_error(e)),
        }
        let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).map_err(disk_error)?;
        let data = serde_json::to_vec(&state).map_err(|e| e.to_string())?;
        f.write_all(&data).and_then(|_| f.sync_all()).map_err(disk_error)?;
        fs::rename(tmp, file).map_err(disk_error)?;
        crate::os::sync_dir(file.parent().expect("jobs home")).map_err(disk_error)?;
    }
    Ok(result)
}

pub struct Store(PathBuf);

impl Store {
    pub fn new(paths: &Paths) -> Result<Self, String> {
        Ok(Self(file(paths, "jobs")?))
    }

    fn with<T>(&self, change: impl FnOnce(&mut Jobs) -> Result<(T, bool), String>) -> Result<T, String> {
        update(&self.0, change)
    }

    pub fn add(&self, destination: Destination, daily: Daily, prompt: &str, now: i64) -> Result<u64, String> {
        if prompt.is_empty() || prompt.len() > 2_000 {
            return Err("Enter a research prompt of 1–2,000 bytes.".into());
        }
        self.with(|state| {
            if state.jobs.len() >= MAX_JOBS {
                return Err(format!("This workspace already has {MAX_JOBS} jobs. Cancel one first."));
            }
            state.next_id = state.next_id.checked_add(1).ok_or("Job IDs exhausted.")?;
            state.jobs.push(Job { id: state.next_id, destination, prompt: prompt.into(), daily, created: now, last: None, history: vec![] });
            Ok((state.next_id, true))
        })
    }

    pub fn list(&self, destination: Option<&Destination>, now: i64) -> Result<String, String> {
        self.with(|state| {
            let lines = state.jobs.iter().filter(|j| destination.is_none_or(|d| j.destination == *d)).map(|j| {
                let prompt: String = j.prompt.split_whitespace().collect::<Vec<_>>().join(" ").chars()
                    .filter(|c| !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
                    .take(100).collect();
                let runs = j.runs();
                let latest = runs.first();
                let status = latest.map_or("scheduled", |r| r.status.label(now - r.occurrence));
                let next = j.daily.next(now);
                let last = latest.map_or_else(String::new, |run| format!("\nLast run: {}", j.run_label(run, now)));
                format!("#{} · daily {} · {status} · {}\nNext scheduled: {next}{last}", j.id, j.daily.label(), crate::gateway::escape_text(&prompt))
            }).collect::<Vec<_>>();
            Ok((if lines.is_empty() { "No scheduled jobs.".into() } else { lines.join("\n\n") }, false))
        })
    }

    /// The job of a chat that runs next: its number, what it's about, and when.
    pub fn upcoming(&self, destination: &Destination, now: i64) -> Result<Option<String>, String> {
        self.with(|state| {
            let next = state.jobs.iter().filter(|j| j.destination == *destination).min_by_key(|j| j.daily.latest(now)).map(|j| {
                let about: String = j.prompt.split_whitespace().collect::<Vec<_>>().join(" ").chars()
                    .filter(|c| !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
                    .take(40).collect();
                format!("#{} {} · {}", j.id, crate::gateway::escape_text(&about), j.daily.next(now))
            });
            Ok((next, false))
        })
    }

    pub fn history(&self, id: u64, destination: Option<&Destination>, now: i64) -> Result<String, String> {
        self.with(|state| {
            let job = state.jobs.iter().find(|j| j.id == id && destination.is_none_or(|d| j.destination == *d))
                .ok_or_else(|| format!("No scheduled job #{id} here."))?;
            let runs = job.runs().into_iter().map(|run| job.run_label(run, now)).collect::<Vec<_>>();
            let history = if runs.is_empty() { "No runs recorded.".into() } else { runs.join("\n\n") };
            Ok((format!("Job #{id} · recent runs\n\n{history}"), false))
        })
    }

    /// Record the latest missed occurrence. Older days while offline are not replayed.
    pub fn record_missed(&self, now: i64, online_since: i64, account: &str, allow: &[String]) -> Result<(), String> {
        self.with(|state| {
            let mut changed = false;
            for j in state.jobs.iter_mut().filter(|j| j.destination.account == account && allow.contains(&j.destination.owner)) {
                let latest = j.daily.latest(now);
                let expired = now - latest >= LATE;
                let occurrence = if expired || latest < online_since { latest } else { latest - DAY };
                if j.pending(occurrence) {
                    let reason = if occurrence < online_since { Reason::Offline } else { Reason::WindowElapsed };
                    j.push_history(Run { occurrence, status: Status::Skipped, reason: Some(reason) });
                    changed = true;
                }
            }
            Ok(((), changed))
        })
    }

    pub fn cancel(&self, id: u64, destination: Option<&Destination>) -> Result<String, String> {
        self.with(|state| {
            let before = state.jobs.len();
            state.jobs.retain(|j| j.id != id || destination.is_some_and(|d| j.destination != *d));
            if state.jobs.len() == before {
                return Err(format!("No scheduled job #{id} here."));
            }
            Ok((format!("Cancelled job #{id}."), true))
        })
    }

    pub fn claim(&self, now: i64, online_since: i64, account: &str, allow: &[String]) -> Result<Option<(Job, i64)>, String> {
        self.with(|state| {
            let next = state.jobs.iter_mut().filter_map(|j| {
                let occurrence = j.daily.latest(now);
                (occurrence >= online_since && now - occurrence < LATE && j.pending(occurrence)
                    && j.destination.account == account && allow.contains(&j.destination.owner))
                    .then_some((occurrence, j))
            }).min_by_key(|(occurrence, j)| (*occurrence, j.id));
            if let Some((occurrence, j)) = next {
                // Keep the legacy last-run field readable by older releases.
                if let Some(old) = j.last.replace(Run { occurrence, status: Status::Running, reason: None }) {
                    j.push_history(old);
                }
                Ok((Some((j.clone(), occurrence)), true))
            } else {
                Ok((None, false))
            }
        })
    }

    pub fn active(&self, id: u64) -> Result<bool, String> {
        self.with(|state| Ok((state.jobs.iter().any(|j| j.id == id), false)))
    }

    pub fn status(&self, id: u64, occurrence: i64, status: Status, reason: Option<Reason>) -> Result<bool, String> {
        self.with(|state| {
            if let Some(run) = state.jobs.iter_mut().find(|j| j.id == id)
                .and_then(|j| j.last.as_mut()).filter(|r| r.occurrence == occurrence)
            {
                run.status = status;
                run.reason = reason;
                Ok((true, true))
            } else {
                Ok((false, false))
            }
        })
    }
}

pub fn add_args(args: &str) -> Result<(Daily, &str), String> {
    let (time, args) = args.split_once(char::is_whitespace).ok_or("Use add HH:MM +HH:MM research prompt.")?;
    let (offset, prompt) = args.trim_start().split_once(char::is_whitespace).ok_or("Use add HH:MM +HH:MM research prompt.")?;
    Ok((Daily::parse(time, offset)?, prompt.trim()))
}

pub fn job_id(arg: &str) -> Result<u64, String> {
    arg.trim().trim_start_matches('#').parse().map_err(|_| "Enter a job number such as 1.".into())
}

pub fn now() -> i64 { crate::session::now() as i64 }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_offsets_roll_across_utc_days() {
        let myt = Daily::parse("07:00", "+08:00").unwrap();
        assert_eq!(myt.latest(DAY), DAY - 3600);
        assert_eq!(myt.latest(DAY - 3601), -3600);
        let west = Daily::parse("23:30", "-05:30").unwrap();
        assert_eq!(west.latest(DAY + 5 * 3600), DAY + 5 * 3600);
        for (t, z) in [("7:00", "+08:00"), ("24:00", "+08:00"), ("07:60", "+08:00"), ("07:00", "-12:01")] {
            assert!(Daily::parse(t, z).is_err());
        }
    }

    #[test]
    fn history_upgrades_old_jobs_and_keeps_missed_runs_private() {
        let (rt, _, base) = crate::tools::tests::test_rt("job-history");
        let store = Store::new(&rt.paths).unwrap();
        let dest = Destination { account: "@bot:x".into(), chat: "!room:x".into(), owner: "@alice:x".into() };
        let due = DAY - 3600;
        // Old files lack both the reason and history fields.
        fs::write(&store.0, serde_json::to_vec(&serde_json::json!({
            "next_id": 1,
            "jobs": [{
                "id": 1, "destination": dest, "prompt": "Find news",
                "daily": {"minute": 420, "offset": 480},
                "created": 1, "last": {"occurrence":due,"status":"Sent"}
            }]
        })).unwrap()).unwrap();
        let next = due + DAY;
        let allow = [dest.owner.clone()];
        store.record_missed(next + 10, next + 1, &dest.account, &allow).unwrap();
        assert!(store.claim(next + 10, next + 1, &dest.account, &allow).unwrap().is_none());
        let history = store.history(1, Some(&dest), next + 10).unwrap();
        assert!(history.contains("1970-01-03 07:00 UTC+08:00 · skipped"));
        assert!(history.contains("connector became ready after the scheduled time"));
        assert!(history.contains("1970-01-02 07:00 UTC+08:00 · sent"));
        let list = store.list(Some(&dest), next + 10).unwrap();
        assert!(list.contains("Next scheduled: 1970-01-04 07:00 UTC+08:00"));
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&store.0).unwrap()).unwrap();
        assert_eq!(saved["jobs"][0]["last"]["status"], "Sent", "legacy readers can still load last run");
        let other = Destination { owner: "@other:x".into(), ..dest.clone() };
        assert!(store.history(1, Some(&other), next).is_err());
        for n in 1..=10 {
            let at = next + n * DAY + LATE;
            store.record_missed(at, next + 1, &dest.account, &allow).unwrap();
        }
        let history = store.history(1, Some(&dest), next + 11 * DAY).unwrap();
        assert_eq!(history.matches("start window elapsed").count(), HISTORY);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn only_one_worker_claims_and_restarts_do_not_replay() {
        let (rt, _, base) = crate::tools::tests::test_rt("job-claim");
        let store = Store::new(&rt.paths).unwrap();
        let dest = Destination { account: "@bot:x".into(), chat: "!room:x".into(), owner: "@alice:x".into() };
        let id = store.add(dest.clone(), Daily::parse("07:00", "+08:00").unwrap(), "Find news", 1).unwrap();
        let due = DAY - 3600;
        let allow = [dest.owner.clone()];
        assert!(store.claim(due + 2, due + 1, &dest.account, &allow).unwrap().is_none(), "offline occurrence");
        assert!(store.claim(due, 1, "@different:x", &allow).unwrap().is_none(), "different bot");
        assert!(store.claim(due, 1, &dest.account, &[]).unwrap().is_none(), "owner removed");
        assert!(store.claim(due + LATE, 1, &dest.account, &allow).unwrap().is_none(), "too late");

        std::thread::scope(|s| {
            // After a long task.
            let attempt = || Store::new(&rt.paths).unwrap().claim(due + 3 * 3600, 1, &dest.account, &allow).unwrap();
            let a = s.spawn(attempt);
            let b = s.spawn(attempt);
            let claims = [a.join().unwrap(), b.join().unwrap()];
            assert_eq!(claims.into_iter().flatten().map(|(job, at)| (job.id, at)).collect::<Vec<_>>(), [(id, due)]);
        });
        let restarted = Store::new(&rt.paths).unwrap();
        assert!(restarted.claim(due + 10, 1, &dest.account, &allow).unwrap().is_none());
        assert!(restarted.list(Some(&dest), due + GRACE + 1).unwrap().contains("interrupted"));
        assert_eq!(restarted.claim(due + DAY, due + 10, &dest.account, &allow).unwrap().unwrap().1, due + DAY);
        let different_room = Destination { chat: "!elsewhere:x".into(), ..dest.clone() };
        assert!(!restarted.list(Some(&different_room), due).unwrap().contains("Find news"));
        assert!(restarted.cancel(id, Some(&different_room)).is_err());
        restarted.cancel(id, Some(&dest)).unwrap();
        assert!(!restarted.active(id).unwrap());
        assert!(!restarted.status(id, due + DAY, Status::Sent, None).unwrap());
        let _ = fs::remove_dir_all(base);
    }
}
