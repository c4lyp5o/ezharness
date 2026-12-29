//! Daily research schedules shared by the gateway and the terminal.
use crate::os::Real;
use crate::paths::Paths;
use crate::reminders;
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

/// An interval in seconds, anchored at its first occurrence (Unix seconds).
/// Occurrences before the anchor do not exist.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "IntervalData", into = "IntervalData")]
pub struct Interval {
    anchor: i64,
    seconds: i64,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct IntervalData { anchor: i64, seconds: i64 }

impl TryFrom<IntervalData> for Interval {
    type Error = String;
    fn try_from(value: IntervalData) -> Result<Self, Self::Error> {
        Self::new(value.anchor, value.seconds)
    }
}

impl From<Interval> for IntervalData {
    fn from(value: Interval) -> Self {
        Self { anchor: value.anchor, seconds: value.seconds }
    }
}

impl Interval {
    pub fn new(anchor: i64, seconds: i64) -> Result<Self, String> {
        if seconds <= 0 { return Err("Interval must be positive.".into()); }
        Ok(Self { anchor, seconds })
    }

    /// Latest occurrence at or before now, if the schedule has started.
    pub fn latest(self, now: i64) -> Option<i64> {
        if now < self.anchor { return None; }
        let elapsed = i128::from(now) - i128::from(self.anchor);
        Some((i128::from(self.anchor) + elapsed / i128::from(self.seconds) * i128::from(self.seconds)) as i64)
    }

    /// First occurrence strictly after now, or None if it exceeds i64.
    pub fn next(self, now: i64) -> Option<i64> {
        match self.latest(now) {
            None => Some(self.anchor),
            Some(latest) => latest.checked_add(self.seconds),
        }
    }
}

/// Stored using the legacy `daily` key or the new `interval` key.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Schedule {
    Daily { daily: Daily },
    Interval { interval: Interval },
}

impl Schedule {
    /// For the reply that approves a job: how often, and the first run.
    pub fn describe(self, now: i64) -> String {
        match self {
            Self::Daily { daily } => format!("every day at {}, next run {}", daily.label(), self.next_label(now)),
            Self::Interval { interval } => format!("{}, first run {}", self.label(), self.timestamp(interval.anchor)),
        }
    }

    fn latest(self, now: i64) -> Option<i64> {
        match self { Self::Daily { daily } => Some(daily.latest(now)), Self::Interval { interval } => interval.latest(now) }
    }
    fn previous(self, at: i64) -> Option<i64> {
        match self { Self::Daily { .. } => at.checked_sub(DAY), Self::Interval { interval } => at.checked_sub(interval.seconds).filter(|t| *t >= interval.anchor) }
    }
    fn next_at(self, now: i64) -> Option<i64> {
        match self { Self::Daily { daily } => daily.latest(now).checked_add(DAY), Self::Interval { interval } => interval.next(now) }
    }
    fn timestamp(self, at: i64) -> String {
        match self { Self::Daily { daily } => daily.timestamp(at), Self::Interval { .. } => Daily::local(at.max(0)).timestamp(at) }
    }
    fn next_label(self, now: i64) -> String {
        self.next_at(now).map(|at| self.timestamp(at)).unwrap_or_else(|| "none".into())
    }
    fn label(self) -> String {
        match self { Self::Daily { daily } => format!("daily {}", daily.label()), Self::Interval { interval } => match interval.seconds { s if s % 3600 == 0 => format!("every {}h", s / 3600), s if s % 60 == 0 => format!("every {}m", s / 60), s => format!("every {s}s") } }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Destination {
    pub account: String,
    pub chat: String,
    pub owner: String,
}

/// Whose jobs and reminders someone may see and change.
#[derive(Clone, Copy)]
pub enum Whose<'a> {
    /// All of them: the terminal, on the owner's own computer.
    All,
    /// Those that reply in this chat.
    Here(&'a Destination),
    /// Also this owner's in other chats. Only for a chat that's verified as the owner's.
    Owner(&'a Destination),
}

impl Whose<'_> {
    pub fn has(self, d: &Destination) -> bool {
        match self {
            Self::All => true,
            Self::Here(to) => d == to,
            Self::Owner(to) => (&d.account, &d.owner) == (&to.account, &to.owner),
        }
    }

    /// Does it reply in another chat than the one that this is for?
    pub fn elsewhere(self, d: &Destination) -> bool {
        matches!(self, Self::Owner(to) if d.chat != to.chat)
    }
}

impl<'a> From<&'a Destination> for Whose<'a> {
    fn from(to: &'a Destination) -> Self {
        Self::Here(to)
    }
}

impl<'a> From<Option<&'a Destination>> for Whose<'a> {
    fn from(to: Option<&'a Destination>) -> Self {
        to.map_or(Self::All, Self::Here)
    }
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
    // Only for host jobs: a release without them can't read these.
    HostJob,
    HostStopped,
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
            Self::HostJob => "host script failed, timed out or changed since approval",
            Self::HostStopped => "host script stopped before it finished",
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

/// A program the owner approved from chat. It runs on the host, outside the
/// sandbox, with the owner's rights, only while its file still has this digest.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostAction {
    /// Absolute path of the interpreter.
    pub interpreter: String,
    /// Absolute path of the script.
    pub script: String,
    pub args: Vec<String>,
    /// SHA-256 of the approved script, in lowercase hex.
    pub sha256: String,
}

pub const HOST_MAX_ARGS: usize = 16;
pub const HOST_MAX_ARG_BYTES: usize = 256;
pub const HOST_MAX_SCRIPT: u64 = 256 * 1024;

fn hostile(c: char) -> bool {
    c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{061c}')
}

impl HostAction {
    pub fn new(interpreter: String, script: String, args: Vec<String>, bytes: &[u8]) -> Result<Self, String> {
        use sha2::{Digest, Sha256};
        let sha256 = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
        let action = Self { interpreter, script, args, sha256 };
        action.validate()?;
        Ok(action)
    }

    pub fn validate(&self) -> Result<(), String> {
        for (what, path) in [("interpreter", &self.interpreter), ("script", &self.script)] {
            if !path.starts_with('/') || path.len() > 4096 || path.contains(hostile) {
                return Err(format!("The {what} must be an absolute path."));
            }
        }
        if self.args.len() > HOST_MAX_ARGS {
            return Err(format!("Use at most {HOST_MAX_ARGS} arguments."));
        }
        if self.args.iter().any(|a| a.len() > HOST_MAX_ARG_BYTES || a.contains(hostile)) {
            return Err(format!("Each argument must be at most {HOST_MAX_ARG_BYTES} bytes, without control characters."));
        }
        self.digest().map(|_| ())
    }

    /// The approved digest as bytes.
    pub fn digest(&self) -> Result<[u8; 32], String> {
        let hex = self.sha256.as_bytes();
        let bad = || "The stored script digest is not valid.".to_string();
        if hex.len() != 64 { return Err(bad()); }
        let mut out = [0u8; 32];
        for (i, pair) in hex.chunks(2).enumerate() {
            let digit = |b: u8| match b { b'0'..=b'9' => Some(b - b'0'), b'a'..=b'f' => Some(b - b'a' + 10), _ => None };
            out[i] = digit(pair[0]).zip(digit(pair[1])).map(|(h, l)| h << 4 | l).ok_or_else(bad)?;
        }
        Ok(out)
    }

    /// The script's file name, safe to show.
    pub fn name(&self) -> String {
        let base = self.script.rsplit('/').next().unwrap_or_default();
        base.chars().filter(|c| !hostile(*c)).take(60).collect()
    }
}

/// Read a script for approval or for a run: a regular file of at most 256 KiB,
/// whose last path component is not a symbolic link.
pub fn read_script(path: &str) -> Result<Vec<u8>, String> {
    if !path.starts_with('/') {
        return Err("The script must be an absolute path.".into());
    }
    let fail = |e: io::Error| format!("Can't read the script: {e}");
    let file = OpenOptions::new().read(true).custom_flags(crate::os::O_NOFOLLOW | crate::os::O_NONBLOCK).open(path).map_err(fail)?;
    let meta = file.metadata().map_err(fail)?;
    if !meta.is_file() {
        return Err("The script must be a regular file.".into());
    }
    if meta.len() > HOST_MAX_SCRIPT {
        return Err("The script is larger than 256 KiB.".into());
    }
    let mut bytes = Vec::new();
    file.take(HOST_MAX_SCRIPT + 1).read_to_end(&mut bytes).map_err(fail)?;
    if bytes.len() as u64 > HOST_MAX_SCRIPT {
        return Err("The script is larger than 256 KiB.".into());
    }
    Ok(bytes)
}

/// Refuse a path that the agent could make lead to something else: one that
/// goes through any of `folders`, where it can change files. Each link on the
/// way counts, not only where the path ends: a `.venv/bin/python` in the
/// workspace is mostly a link to the system's, and the agent can replace it.
/// Folders are told apart by what they are and not by name, so another mount
/// of the same folder is found too.
#[cfg(target_os = "linux")]
pub fn out_of_reach(what: &str, path: &str, folders: &[PathBuf]) -> Result<(), String> {
    use std::collections::VecDeque;
    use std::ffi::OsString;
    use std::os::unix::fs::MetadataExt;
    use std::path::Component;
    fn parts(p: &Path) -> Vec<OsString> {
        p.components().filter(|c| matches!(c, Component::Normal(_) | Component::ParentDir)).map(|c| c.as_os_str().to_owned()).collect()
    }
    let fail = |p: &Path, e: io::Error| format!("Can't check the {what} at {}: {e}", p.display());
    if !path.starts_with('/') {
        return Err(format!("The {what} must be an absolute path."));
    }
    let mut theirs = vec![];
    for f in folders {
        match fs::metadata(f) {
            Ok(m) => theirs.push((m.dev(), m.ino())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(fail(f, e)),
        }
    }
    let check = |p: &Path, m: &fs::Metadata| if theirs.contains(&(m.dev(), m.ino())) {
        Err(format!("The {what} is in {}, or a link on the way to it is. The agent can change files there, so it could run its own program outside the sandbox. Use one that is somewhere else.", p.display()))
    } else {
        Ok(())
    };
    // Without links in it, always.
    let mut at = PathBuf::from("/");
    let mut left: VecDeque<OsString> = parts(Path::new(path)).into();
    let mut links = 0;
    check(&at, &fs::symlink_metadata(&at).map_err(|e| fail(&at, e))?)?;
    while let Some(part) = left.pop_front() {
        if part == ".." {
            at.pop();
            continue;
        }
        let next = at.join(&part);
        let meta = fs::symlink_metadata(&next).map_err(|e| fail(&next, e))?;
        if !meta.is_symlink() {
            check(&next, &meta)?;
            at = next;
            continue;
        }
        links += 1;
        if links > 40 {
            return Err(format!("The {what} has too many links on the way to it."));
        }
        let to = fs::read_link(&next).map_err(|e| fail(&next, e))?;
        if to.is_absolute() {
            at = PathBuf::from("/");
        }
        for p in parts(&to).into_iter().rev() {
            left.push_front(p);
        }
    }
    Ok(())
}

/// What `!jobs host ...` asks for, before the script is read.
pub struct HostRequest {
    pub schedule: Schedule,
    pub interpreter: String,
    pub script: String,
    pub args: Vec<String>,
}

/// `every 30m|2h INTERPRETER SCRIPT [ARGS]` or `daily HH:MM +HH:MM INTERPRETER SCRIPT [ARGS]`.
/// Arguments are split at whitespace; there is no quoting.
pub fn host_args(args: &str, now: i64) -> Result<HostRequest, String> {
    let usage = "Use `host every 30m|2h INTERPRETER SCRIPT [ARGS]` or `host daily HH:MM +HH:MM INTERPRETER SCRIPT [ARGS]`.";
    let mut words = args.split_whitespace();
    let mut next = || words.next().ok_or_else(|| usage.to_string());
    let schedule = match next()? {
        "every" => {
            let every = next()?;
            let (n, unit) = every.strip_suffix('m').map(|n| (n, 60)).or_else(|| every.strip_suffix('h').map(|n| (n, 3600))).unwrap_or(("", 0));
            let n: i64 = if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) || n.len() > 4 { 0 } else { n.parse().unwrap_or(0) };
            let seconds = n * unit;
            if !(60..=DAY).contains(&seconds) {
                return Err("The interval must be from 1m to 24h, like `30m` or `2h`.".into());
            }
            // The first run is one interval after approval.
            let anchor = now.checked_add(seconds).ok_or("The time is out of range.")?;
            Schedule::Interval { interval: Interval::new(anchor, seconds)? }
        }
        "daily" => {
            let time = next()?;
            Schedule::Daily { daily: Daily::parse(time, next()?)? }
        }
        _ => return Err(usage.into()),
    };
    let interpreter = next()?.to_string();
    let script = next()?.to_string();
    let args: Vec<String> = words.map(str::to_owned).collect();
    // Same checks as at run time.
    HostAction { interpreter: interpreter.clone(), script: script.clone(), args: args.clone(), sha256: "0".repeat(64) }.validate()?;
    Ok(HostRequest { schedule, interpreter, script, args })
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Job {
    pub id: u64,
    pub destination: Destination,
    /// Empty for host jobs, and then left out of the file, so that a release
    /// without host jobs fails to load the store instead of researching nothing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt: String,
    #[serde(flatten)]
    schedule: Schedule,
    /// When it was made or last resumed: only later occurrences count.
    created: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    paused: bool,
    last: Option<Run>,
    #[serde(default)]
    history: Vec<Run>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<HostAction>,
}

impl Job {
    /// What the job is about, safe to show: its prompt, or the host script's name.
    fn about(&self, max: usize) -> String {
        match &self.host {
            Some(host) => format!("host: {}", host.name()),
            None => self.prompt.split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|c| !hostile(*c)).take(max).collect(),
        }
    }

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

    // Creation itself is not an eligible occurrence, even when it equals the anchor.
    fn pending(&self, occurrence: i64) -> bool {
        occurrence > self.created && self.last.iter().chain(&self.history).all(|r| occurrence > r.occurrence)
    }

    fn run_label(&self, run: &Run, now: i64) -> String {
        let status = run.status.label(now - run.occurrence);
        let reason = run.reason.map(Reason::label).or_else(|| {
            (status == "interrupted").then_some("gateway exited before confirming completion")
        });
        let due = self.schedule.timestamp(run.occurrence);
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
        self.add_schedule(destination, Schedule::Daily { daily }, prompt, now)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn add_interval(&self, destination: Destination, interval: Interval, prompt: &str, now: i64) -> Result<u64, String> {
        self.add_schedule(destination, Schedule::Interval { interval }, prompt, now)
    }

    /// An owner-approved program, run on the host. Only chat commands call this.
    pub fn add_host(&self, destination: Destination, schedule: Schedule, action: HostAction, now: i64) -> Result<u64, String> {
        action.validate()?;
        self.push(destination, schedule, "", Some(action), now)
    }

    fn add_schedule(&self, destination: Destination, schedule: Schedule, prompt: &str, now: i64) -> Result<u64, String> {
        if prompt.is_empty() || prompt.len() > 2_000 {
            return Err("Enter a research prompt of 1–2,000 bytes.".into());
        }
        self.push(destination, schedule, prompt, None, now)
    }

    fn push(&self, destination: Destination, schedule: Schedule, prompt: &str, host: Option<HostAction>, now: i64) -> Result<u64, String> {
        self.with(|state| {
            if state.jobs.len() >= MAX_JOBS {
                return Err(format!("This workspace already has {MAX_JOBS} jobs. Cancel one first."));
            }
            state.next_id = state.next_id.checked_add(1).ok_or("Job IDs exhausted.")?;
            state.jobs.push(Job { id: state.next_id, destination, prompt: prompt.into(), schedule, created: now, paused: false, last: None, history: vec![], host });
            Ok((state.next_id, true))
        })
    }

    pub fn list<'a>(&self, whose: impl Into<Whose<'a>>, now: i64) -> Result<String, String> {
        let whose = whose.into();
        self.with(|state| {
            let lines = state.jobs.iter().filter(|j| whose.has(&j.destination)).map(|j| {
                let prompt = j.about(100);
                let runs = j.runs();
                let latest = runs.first();
                let status = latest.map_or("scheduled", |r| r.status.label(now - r.occurrence));
                let next = if j.paused { "none, it's paused".into() } else { j.schedule.next_label(now) };
                let last = latest.map_or_else(String::new, |run| format!("\nLast run: {}", j.run_label(run, now)));
                let place = if whose.elsewhere(&j.destination) { "\nReplies in another room" } else { "" };
                format!("#{} · {} · {status} · {}\nNext scheduled: {next}{last}{place}", j.id, j.schedule.label(), crate::gateway::escape_text(&prompt))
            }).collect::<Vec<_>>();
            Ok((if lines.is_empty() { "No scheduled jobs.".into() } else { lines.join("\n\n") }, false))
        })
    }

    /// The job of a chat that runs next: its number, what it's about, and when.
    pub fn upcoming(&self, destination: &Destination, now: i64) -> Result<Option<String>, String> {
        self.with(|state| {
            let next = state.jobs.iter().filter(|j| j.destination == *destination && !j.paused).filter_map(|j| j.schedule.next_at(now).map(|at| (at, j))).min_by_key(|(at, _)| *at).map(|(_, j)| j).map(|j| {
                let about = j.about(40);
                format!("#{} {} · {}", j.id, crate::gateway::escape_text(&about), j.schedule.next_label(now))
            });
            Ok((next, false))
        })
    }

    pub fn history<'a>(&self, id: u64, whose: impl Into<Whose<'a>>, now: i64) -> Result<String, String> {
        let whose = whose.into();
        self.with(|state| {
            let job = state.jobs.iter().find(|j| j.id == id && whose.has(&j.destination))
                .ok_or_else(|| format!("No scheduled job #{id} here."))?;
            let runs = job.runs().into_iter().map(|run| job.run_label(run, now)).collect::<Vec<_>>();
            let history = if runs.is_empty() { "No runs recorded.".into() } else { runs.join("\n\n") };
            let title = if job.host.is_some() { format!("Job #{id} · {} · recent runs", crate::gateway::escape_text(&job.about(40))) } else { format!("Job #{id} · recent runs") };
            Ok((format!("{title}\n\n{history}"), false))
        })
    }

    /// Record the latest missed occurrence. Older days while offline are not replayed.
    pub fn record_missed(&self, now: i64, online_since: i64, account: &str, allow: &[String]) -> Result<(), String> {
        self.with(|state| {
            let mut changed = false;
            for j in state.jobs.iter_mut().filter(|j| !j.paused && j.destination.account == account && allow.contains(&j.destination.owner)) {
                let Some(latest) = j.schedule.latest(now) else { continue };
                let expired = now.saturating_sub(latest) >= LATE;
                let occurrence = if expired || latest < online_since { Some(latest) } else { j.schedule.previous(latest) };
                let Some(occurrence) = occurrence else { continue };
                if j.pending(occurrence) {
                    let reason = if occurrence < online_since { Reason::Offline } else { Reason::WindowElapsed };
                    // Keep last available for status updates to an active run, even
                    // when newer intervals have elapsed during research or delivery.
                    j.push_history(Run { occurrence, status: Status::Skipped, reason: Some(reason) });
                    changed = true;
                }
            }
            Ok(((), changed))
        })
    }

    pub fn cancel<'a>(&self, id: u64, whose: impl Into<Whose<'a>>) -> Result<String, String> {
        let whose = whose.into();
        self.with(|state| {
            let before = state.jobs.len();
            state.jobs.retain(|j| j.id != id || !whose.has(&j.destination));
            if state.jobs.len() == before {
                return Err(format!("No scheduled job #{id} here."));
            }
            Ok((format!("Cancelled job #{id}."), true))
        })
    }

    /// Leave out a job's scheduled runs, or go on with them. Runs that it missed
    /// while it was paused aren't made up for.
    pub fn pause(&self, id: u64, whose: Whose, paused: bool, now: i64) -> Result<String, String> {
        self.with(|state| {
            let j = state.jobs.iter_mut().find(|j| j.id == id && whose.has(&j.destination)).ok_or_else(|| format!("No scheduled job #{id} here."))?;
            if j.paused == paused {
                return Ok((format!("Job #{id} {}.", if paused { "is already paused" } else { "isn't paused" }), false));
            }
            j.paused = paused;
            if !paused {
                j.created = j.created.max(now);
            }
            Ok((if paused { format!("⏸️ Paused job #{id}. `!jobs resume {id}` goes on with it.") } else { format!("▶️ Job #{id} goes on. Next run: {}", j.schedule.next_label(now)) }, true))
        })
    }

    /// Have one of this owner's jobs, or all of them, reply in this chat. Returns
    /// the numbers of those that didn't yet.
    pub fn move_to(&self, id: Option<u64>, to: &Destination) -> Result<Vec<u64>, String> {
        self.with(|state| {
            let mine = |j: &&mut Job| id.is_none_or(|id| j.id == id) && Whose::Owner(to).has(&j.destination);
            let mut jobs = state.jobs.iter_mut().filter(mine).peekable();
            if let (Some(id), None) = (id, jobs.peek()) {
                return Err(format!("No scheduled job #{id} here."));
            }
            let moved: Vec<_> = jobs.filter(|j| j.destination != *to).map(|j| { j.destination = to.clone(); j.id }).collect();
            let changed = !moved.is_empty();
            Ok((moved, changed))
        })
    }

    /// `cancel` for the agent's tool. Host jobs are the user's alone.
    pub fn cancel_by_agent(&self, id: u64, destination: &Destination) -> Result<String, String> {
        // A job never becomes a host job, so checking first is enough.
        if self.with(|state| Ok((state.jobs.iter().any(|j| j.id == id && j.destination == *destination && j.host.is_some()), false)))? {
            return Err(format!("Job #{id} is a host job. Only the user can cancel it, by sending `!jobs cancel {id}`."));
        }
        self.cancel(id, Some(destination))
    }

    pub fn claim(&self, now: i64, online_since: i64, account: &str, allow: &[String]) -> Result<Option<(Job, i64)>, String> {
        self.with(|state| {
            let next = state.jobs.iter_mut().filter_map(|j| {
                let occurrence = j.schedule.latest(now)?;
                (!j.paused && occurrence >= online_since && now.saturating_sub(occurrence) < LATE && j.pending(occurrence)
                    // Runs claimed in this session can still be active even after GRACE.
                    // Only recover an interrupted run from before this connector came online.
                    && !j.last.as_ref().is_some_and(|r| matches!(r.status, Status::Running | Status::Sending)
                        && !(r.occurrence < online_since && now.saturating_sub(r.occurrence) > GRACE))
                    && j.destination.account == account && allow.contains(&j.destination.owner)
                    // Host jobs execute only through the Linux runner.
                    && (j.host.is_none() || cfg!(target_os = "linux")))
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

    /// Take a job to run now, as the user asked. Its schedule stays as it is. Only
    /// for when no job is running here: what the store says is running is then
    /// from another time, and left alone until it's surely over.
    pub fn claim_now(&self, id: u64, whose: Whose, now: i64) -> Result<(Job, i64), String> {
        self.with(|state| {
            let j = state.jobs.iter_mut().find(|j| j.id == id && whose.has(&j.destination)).ok_or_else(|| format!("No scheduled job #{id} here."))?;
            if j.last.as_ref().is_some_and(|r| matches!(r.status, Status::Running | Status::Sending) && now.saturating_sub(r.occurrence) <= GRACE) {
                return Err(format!("Job #{id} may still be running. Try again in a few minutes."));
            }
            let occurrence = j.runs().first().map_or(now, |r| now.max(r.occurrence + 1));
            if let Some(old) = j.last.replace(Run { occurrence, status: Status::Running, reason: None }) {
                j.push_history(old);
            }
            Ok(((j.clone(), occurrence), true))
        })
    }

    fn any(&self) -> Result<bool, String> {
        self.with(|state| Ok((!state.jobs.is_empty(), false)))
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

/// `/jobs` in the terminal and the browser, and `ezharness jobs`: everything of
/// this workspace. What makes a job reply somewhere takes the bot's chat.
/// `lead` is how the user wrote it. Returns Markdown.
pub fn command(paths: &Paths, args: &str, lead: &str) -> Result<String, String> {
    let (verb, arg) = args.trim().split_once(char::is_whitespace).unwrap_or((args.trim(), ""));
    if matches!(verb, "" | "list") {
        let (reminders, jobs) = if paths.state.is_dir() { (reminders::list(paths, Whose::All)?, Store::new(paths)?.any()?) } else { (vec![], false) };
        if reminders.is_empty() && !jobs {
            let others = elsewhere(paths);
            return Ok(match others.is_empty() {
                true => "No jobs or reminders. You add them in your encrypted chat with the bot: `!jobs`.".into(),
                false => format!("No jobs or reminders in this workspace. There are some in:\n\n{}", others.iter().map(|p| format!("`ezharness -C {} jobs`", shown(p))).collect::<Vec<_>>().join("\n\n")),
            });
        }
        let mut all: Vec<_> = reminders.iter().map(|r| crate::gateway::escape_text(r)).collect();
        if jobs {
            all.push(Store::new(paths)?.list(Whose::All, now())?);
        }
        all.push(format!("`{lead} history ID` · `{lead} pause ID` · `{lead} resume ID` · `{lead} cancel ID`"));
        return Ok(all.join("\n\n"));
    }
    match verb {
        "history" => Store::new(paths)?.history(job_id(arg)?, Whose::All, now()),
        "pause" => Store::new(paths)?.pause(job_id(arg)?, Whose::All, true, now()).map(|s| s.replace("!jobs", lead)),
        "resume" => Store::new(paths)?.pause(job_id(arg)?, Whose::All, false, now()),
        "cancel" | "delete" | "remove" => match reminders::id(arg) {
            Some(id) => reminders::cancel(paths, id, Whose::All),
            None => Store::new(paths)?.cancel(job_id(arg)?, Whose::All),
        },
        "add" | "host" | "run" | "move" => Err(format!("The bot does that: send `!jobs {verb}` in your encrypted chat with it.")),
        _ => Err(format!("Use `{lead}`, `{lead} history ID`, `{lead} pause ID`, `{lead} resume ID` or `{lead} cancel ID`.")),
    }
}

/// A folder, as it can be typed in a shell.
fn shown(p: &Path) -> String {
    let s = p.to_string_lossy();
    if s.chars().all(|c| c.is_alphanumeric() || "/\\:._-".contains(c)) { crate::paths::tilde(p) } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

/// Other workspaces with jobs or reminders. The bot's is mostly not the folder
/// that the user is in.
fn elsewhere(paths: &Paths) -> Vec<PathBuf> {
    let has = |state: &Path| ["jobs", "reminders"].iter().any(|what| {
        let all = fs::read(state.join(format!("{what}.json"))).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
        all.is_some_and(|v| v[*what].as_array().is_some_and(|a| !a.is_empty()))
    });
    let mut found: Vec<_> = fs::read_dir(paths.home.join(crate::paths::PROJECTS)).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|state| *state != paths.state && has(state))
        .filter_map(|state| Some(PathBuf::from(fs::read_to_string(state.join("path")).ok()?.trim())))
        .filter(|root| root.is_dir()).collect();
    found.sort();
    found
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

    fn dest() -> Destination { Destination { account: "bot".into(), chat: "chat".into(), owner: "owner".into() } }

    #[test]
    fn jobs_of_another_workspace_are_pointed_out() {
        let (rt, _, base) = crate::tools::tests::test_rt("jobs-elsewhere");
        let bot = base.join("the bot's");
        fs::create_dir_all(&bot).unwrap();
        let bot = Paths::new(rt.paths.home.clone(), bot.real().unwrap());
        bot.ensure().unwrap();
        assert!(command(&rt.paths, "", "/jobs").unwrap().contains("You add them in"));
        Store::new(&bot).unwrap().add_interval(dest(), Interval::new(100, 60).unwrap(), "news", 99).unwrap();
        let said = command(&rt.paths, "", "/jobs").unwrap();
        assert!(said.contains("There are some in") && said.contains("the bot"), "{said}");
        #[cfg(unix)]
        assert!(said.contains("the bot'\\''s' jobs`"), "it can be pasted in a shell: {said}");
        let said = command(&bot, "", "ezharness jobs").unwrap();
        assert!(said.contains("news") && said.contains("`ezharness jobs pause ID`"), "{said}");
        assert!(command(&bot, "pause 1", "ezharness jobs").unwrap().contains("`ezharness jobs resume 1`"));
        assert!(command(&bot, "run 1", "/jobs").unwrap_err().contains("`!jobs run`") && command(&bot, "nope", "/jobs").is_err());
        command(&bot, "delete 1", "/jobs").unwrap();
        assert!(!Store::new(&bot).unwrap().active(1).unwrap());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_paused_job_waits_and_makes_up_for_nothing() {
        let (rt, _, base) = crate::tools::tests::test_rt("jobs-paused");
        let store = Store::new(&rt.paths).unwrap();
        let (to, allow) = (dest(), ["owner".to_string()]);
        store.add_interval(to.clone(), Interval::new(100, 60).unwrap(), "news", 99).unwrap();
        store.pause(1, Whose::Here(&to), true, 101).unwrap();
        assert!(store.claim(161, 0, "bot", &allow).unwrap().is_none(), "paused");
        store.record_missed(5_000, 4_000, "bot", &allow).unwrap();
        assert!(store.history(1, &to, 5_000).unwrap().contains("No runs recorded"), "not missed either");
        assert!(store.upcoming(&to, 161).unwrap().is_none() && store.list(None, 161).unwrap().contains("it's paused"));
        assert!(store.pause(1, Whose::Here(&to), true, 161).unwrap().contains("already"));
        // The user can still run it, and it stays paused.
        let (_, at) = store.claim_now(1, Whose::Here(&to), 165).unwrap();
        store.status(1, at, Status::Sent, None).unwrap();
        assert!(store.claim(221, 0, "bot", &allow).unwrap().is_none());
        // The one of 220 was during the pause, the next is 280.
        store.pause(1, Whose::Here(&to), false, 230).unwrap();
        assert!(store.claim(231, 0, "bot", &allow).unwrap().is_none());
        assert_eq!(store.claim(281, 0, "bot", &allow).unwrap().unwrap().1, 280);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn an_owner_manages_and_moves_their_jobs_from_another_chat() {
        let (rt, _, base) = crate::tools::tests::test_rt("jobs-move");
        let store = Store::new(&rt.paths).unwrap();
        let old = dest();
        let new = Destination { chat: "alerts".into(), ..old.clone() };
        let stranger = Destination { owner: "mallory".into(), ..new.clone() };
        for _ in 0..2 { store.add_interval(old.clone(), Interval::new(100, 60).unwrap(), "news", 99).unwrap(); }
        for whose in [Whose::Here(&new), Whose::Owner(&stranger), Whose::Owner(&Destination { account: "bot2".into(), ..old.clone() })] {
            assert!(store.list(whose, 99).unwrap().contains("No scheduled jobs"));
            assert!(store.history(1, whose, 99).is_err() && store.cancel(1, whose).is_err());
            assert!(store.pause(1, whose, true, 99).is_err() && store.claim_now(1, whose, 99).is_err());
        }
        assert!(store.move_to(Some(1), &stranger).is_err() && store.move_to(None, &stranger).unwrap().is_empty());
        assert_eq!(store.list(Whose::Owner(&new), 99).unwrap().matches("Replies in another room").count(), 2);
        assert_eq!(store.move_to(Some(1), &new).unwrap(), [1]);
        assert_eq!(store.move_to(None, &new).unwrap(), [2], "only the one that wasn't there yet");
        assert!(store.move_to(Some(3), &new).is_err());
        assert!(store.list(&old, 99).unwrap().contains("No scheduled jobs"));
        assert!(!store.list(Whose::Owner(&new), 99).unwrap().contains("another room"));
        // The schedule is as it was, and it replies in the new chat.
        let (job, at) = store.claim(161, 0, "bot", &["owner".to_string()]).unwrap().unwrap();
        assert_eq!((job.destination, at), (new.clone(), 160));
        store.cancel(2, Whose::Owner(&old)).unwrap();
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn host_commands_parse_and_reject() {
        let ok = host_args("every 30m /usr/bin/python3 /opt/check.py --fast x", 1_000).unwrap();
        assert_eq!((ok.interpreter.as_str(), ok.script.as_str(), ok.args.as_slice()), ("/usr/bin/python3", "/opt/check.py", ["--fast".to_string(), "x".to_string()].as_slice()));
        assert!(ok.schedule.describe(1_000).starts_with(&format!("every 30m, first run {}", Daily::local(2_800).timestamp(2_800))));
        assert!(host_args("every 24h /bin/sh /s.sh", 0).is_ok() && host_args("every 1m /bin/sh /s.sh", 0).is_ok());
        let daily = host_args("daily 07:00 +08:00 /bin/sh /s.sh", 0).unwrap();
        assert!(daily.schedule.describe(0).starts_with("every day at 07:00 UTC+08:00"));
        let bad = [
            "every 0m /bin/sh /s.sh", "every 25h /bin/sh /s.sh", "every 1441m /bin/sh /s.sh", "every 30s /bin/sh /s.sh", "every m /bin/sh /s.sh",
            "every -5m /bin/sh /s.sh", "every 30 /bin/sh /s.sh", "every 30m", "every 30m /bin/sh", "daily 7am +08:00 /bin/sh /s.sh",
            "daily 07:00 /bin/sh /s.sh", "weekly /bin/sh /s.sh", "", "every 30m sh /s.sh", "every 30m /bin/sh s.sh", "every 30m /bin/sh ./s.sh",
            "every 30m /bin/sh /s.sh a\u{0}b", "every 30m /bin/sh /s.sh a\u{202e}b",
        ];
        for text in bad { assert!(host_args(text, 0).is_err(), "{text:?}"); }
        let long = "x".repeat(257);
        assert!(host_args(&format!("every 30m /bin/sh /s.sh {long}"), 0).is_err());
        assert!(host_args(&format!("every 30m /bin/sh /s.sh {}", "y".repeat(256)), 0).is_ok());
        assert!(host_args(&format!("every 30m /bin/sh /s.sh {}", ["a"; 17].join(" ")), 0).is_err());
        assert!(host_args(&format!("every 30m /bin/sh /s.sh {}", ["a"; 16].join(" ")), 0).is_ok());
    }

    #[test]
    #[cfg(target_os = "linux")] // `claim` gives out host jobs only there
    fn host_job_round_trips_and_legacy_store_loads() {
        let (rt, _, base) = crate::tools::tests::test_rt("host-store");
        let store = Store::new(&rt.paths).unwrap();
        let action = HostAction::new("/bin/sh".into(), "/opt/dir/check.sh".into(), vec!["a".into()], b"echo hi").unwrap();
        assert_eq!(action.sha256.len(), 64);
        let id = store.add_host(dest(), Schedule::Interval { interval: Interval::new(100, 60).unwrap() }, action.clone(), 99).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&store.0).unwrap()).unwrap();
        assert_eq!(saved["jobs"][0]["host"]["script"], "/opt/dir/check.sh");
        assert!(saved["jobs"][0].get("prompt").is_none(), "an older release must not read a host job as research");
        let (job, occurrence) = store.claim(100, 0, "bot", &["owner".into()]).unwrap().unwrap();
        assert_eq!((job.host, job.prompt.as_str(), occurrence), (Some(action), "", 100));
        let list = store.list(Some(&dest()), 100).unwrap();
        assert!(list.contains("host: check.sh") && !list.contains("/opt/dir"), "{list}");
        assert!(store.upcoming(&dest(), 100).unwrap().unwrap().contains("host: check.sh"));
        assert!(store.history(id, Some(&dest()), 100).unwrap().contains("host: check.sh"));
        assert!(store.cancel(id, Some(&dest())).is_ok());
        // A research job's file is as it was, with no `host` key; a legacy file has none.
        store.add_interval(dest(), Interval::new(100, 60).unwrap(), "news", 99).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&store.0).unwrap()).unwrap();
        assert!(saved["jobs"][0].get("host").is_none() && saved["jobs"][0]["prompt"] == "news");
        fs::write(&store.0, serde_json::to_vec(&serde_json::json!({
            "next_id": 1, "jobs": [{"id": 1, "destination": dest(), "prompt": "Find news", "daily": {"minute": 420, "offset": 480}, "created": 1, "last": null}]
        })).unwrap()).unwrap();
        let (job, _) = store.claim(DAY - 3600, 0, "bot", &["owner".into()]).unwrap().unwrap();
        assert!(job.host.is_none() && job.prompt == "Find news");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn host_jobs_count_toward_the_limit_and_are_checked() {
        let (rt, _, base) = crate::tools::tests::test_rt("host-limit");
        let store = Store::new(&rt.paths).unwrap();
        let schedule = Schedule::Interval { interval: Interval::new(100, 60).unwrap() };
        let action = HostAction::new("/bin/sh".into(), "/s.sh".into(), vec![], b"x").unwrap();
        for _ in 0..MAX_JOBS - 1 { store.add_host(dest(), schedule, action.clone(), 1).unwrap(); }
        store.add_interval(dest(), Interval::new(100, 60).unwrap(), "news", 1).unwrap();
        assert!(store.add_host(dest(), schedule, action.clone(), 1).unwrap_err().contains("16 jobs"));
        let relative = HostAction { script: "s.sh".into(), ..action.clone() };
        assert!(HostAction::new("/bin/sh".into(), "s.sh".into(), vec![], b"x").is_err());
        assert!(Store::new(&rt.paths).unwrap().add_host(dest(), schedule, relative, 1).is_err());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    #[cfg(unix)] // absolute Unix paths and a symbolic link
    fn scripts_are_read_only_as_small_regular_files_without_links() {
        let (_, _, base) = crate::tools::tests::test_rt("host-script");
        let file = base.join("s.sh");
        fs::write(&file, "echo hi").unwrap();
        assert_eq!(read_script(file.to_str().unwrap()).unwrap(), b"echo hi");
        std::os::unix::fs::symlink(&file, base.join("link.sh")).unwrap();
        assert!(read_script(base.join("link.sh").to_str().unwrap()).is_err());
        assert!(read_script(base.to_str().unwrap()).is_err());
        assert!(read_script("s.sh").is_err());
        fs::write(base.join("big.sh"), vec![b'#'; HOST_MAX_SCRIPT as usize + 1]).unwrap();
        assert!(read_script(base.join("big.sh").to_str().unwrap()).unwrap_err().contains("256 KiB"));
        fs::write(base.join("max.sh"), vec![b'#'; HOST_MAX_SCRIPT as usize]).unwrap();
        assert!(read_script(base.join("max.sh").to_str().unwrap()).is_ok());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_path_through_the_agents_folders_is_refused() {
        use std::os::unix::fs::symlink;
        let (_, _, base) = crate::tools::tests::test_rt("host-reach");
        let (mine, ws) = (base.join("mine"), base.join("ws"));
        fs::create_dir_all(mine.join("bin")).unwrap();
        fs::create_dir_all(ws.join(".venv/bin")).unwrap();
        fs::create_dir_all(base.join("ws-other")).unwrap();
        for f in ["mine/bin/python", "ws/.venv/bin/own", "ws-other/python"] { fs::write(base.join(f), "").unwrap(); }
        // From the workspace to a program elsewhere, as a venv has it.
        symlink(mine.join("bin/python"), ws.join(".venv/bin/python")).unwrap();
        symlink(ws.join(".venv/bin/python"), mine.join("through")).unwrap();
        symlink("../ws/.venv/bin/own", mine.join("into")).unwrap();
        symlink(&ws, mine.join("folder")).unwrap();
        symlink("bin/python", mine.join("fine")).unwrap();
        symlink("bin", mine.join("fine-folder")).unwrap();
        symlink("loop", mine.join("loop")).unwrap();
        let folders = [ws.clone(), base.join("not-there")];
        let look = |p: &str| out_of_reach("interpreter", base.join(p).to_str().unwrap(), &folders);
        for p in ["mine/bin/python", "mine/fine", "mine/fine-folder/python", "mine/../mine/fine", "ws-other/python"] {
            look(p).unwrap_or_else(|e| panic!("{p}: {e}"));
        }
        for p in ["ws/.venv/bin/own", "ws/.venv/bin/python", "mine/through", "mine/into", "mine/folder/.venv/bin/python", "mine/../ws/.venv/bin/own", "ws/../mine/bin/python"] {
            assert!(look(p).expect_err(p).contains("The agent can change files there"), "{p}");
        }
        assert!(look("mine/loop").unwrap_err().contains("too many links"));
        assert!(look("mine/missing").unwrap_err().contains("Can't check"));
        assert!(out_of_reach("interpreter", "bin/sh", &folders).is_err());
        out_of_reach("interpreter", "/bin/sh", &folders).unwrap();
        // A folder that is the workspace itself, and one with all in it.
        assert!(out_of_reach("interpreter", "/bin/sh", &["/".into()]).is_err());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn interrupted_interval_recovers_after_grace() {
        for (name, status) in [("running", Status::Running), ("sending", Status::Sending)] {
            let (rt, _, _) = crate::tools::tests::test_rt(&format!("stale-{name}"));
            let store = Store::new(&rt.paths).unwrap();
            let dest = Destination { account: "bot".into(), chat: "chat".into(), owner: "owner".into() };
            let allow = [dest.owner.clone()];
            let id = store.add_interval(dest.clone(), Interval::new(100, 1).unwrap(), "news", 99).unwrap();
            assert!(store.claim(100, 0, &dest.account, &allow).unwrap().is_some());
            store.status(id, 100, status, None).unwrap();
            assert!(store.claim(100 + GRACE, 101, &dest.account, &allow).unwrap().is_none());
            assert!(store.claim(101 + GRACE, 0, &dest.account, &allow).unwrap().is_none());
            assert_eq!(store.claim(101 + GRACE, 101, &dest.account, &allow).unwrap().unwrap().1, 101 + GRACE);
            assert!(store.history(id, Some(&dest), 101 + GRACE).unwrap().contains("interrupted"));
            assert!(!store.status(id, 100, Status::Sent, None).unwrap());
        }
    }

    #[test]
    fn missed_intervals_preserve_active_last_and_status_updates() {
        for (name, status) in [("running", Status::Running), ("sending", Status::Sending)] {
            let (rt, _, _) = crate::tools::tests::test_rt(&format!("missed-active-{name}"));
            let store = Store::new(&rt.paths).unwrap();
            let dest = Destination { account: "bot".into(), chat: "chat".into(), owner: "owner".into() };
            let allow = [dest.owner.clone()];
            let id = store.add_interval(dest.clone(), Interval::new(100, 60).unwrap(), "news", 99).unwrap();
            assert_eq!(store.claim(100, 0, &dest.account, &allow).unwrap().unwrap().1, 100);
            assert!(store.status(id, 100, status, None).unwrap());
            store.record_missed(280, 0, &dest.account, &allow).unwrap();
            store.record_missed(280, 0, &dest.account, &allow).unwrap();
            let state: serde_json::Value = serde_json::from_slice(&fs::read(&store.0).unwrap()).unwrap();
            assert_eq!(state["jobs"][0]["last"]["occurrence"], 100);
            assert_eq!(state["jobs"][0]["last"]["status"], if name == "running" { "Running" } else { "Sending" });
            let history = state["jobs"][0]["history"].as_array().unwrap();
            assert_eq!(history.len(), 1);
            assert_eq!(history[0]["occurrence"], 220);
            assert_eq!(history[0]["status"], "Skipped");
            assert!(store.status(id, 100, Status::Sent, None).unwrap());
        }
    }

    #[test]
    fn interval_store_claim_and_missed() {
        let (rt, _, _) = crate::tools::tests::test_rt("interval-store");
        let store = Store::new(&rt.paths).unwrap();
        let dest = Destination { account: "bot".into(), chat: "chat".into(), owner: "owner".into() };
        let allow = [dest.owner.clone()];
        store.add_interval(dest.clone(), Interval::new(100, 60).unwrap(), "news", 99).unwrap();
        store.record_missed(99, 0, &dest.account, &allow).unwrap();
        assert!(store.claim(99, 0, &dest.account, &allow).unwrap().is_none());
        assert_eq!(store.claim(100, 0, &dest.account, &allow).unwrap().unwrap().1, 100);
        assert!(store.claim(100, 0, &dest.account, &allow).unwrap().is_none());
        store.status(1, 100, Status::Sent, None).unwrap();
        store.record_missed(225, 221, &dest.account, &allow).unwrap();
        assert!(store.claim(225, 221, &dest.account, &allow).unwrap().is_none());
        assert!(store.history(1, Some(&dest), 225).unwrap().contains("skipped"));
        assert!(store.list(Some(&dest), 225).unwrap().contains("every 1m ·"));
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&store.0).unwrap()).unwrap();
        assert_eq!(saved["jobs"][0]["interval"]["seconds"], 60);
    }

    #[test]
    fn interval_creation_active_and_coalesced_missed() {
        let (rt, _, _) = crate::tools::tests::test_rt("interval-active");
        let store = Store::new(&rt.paths).unwrap();
        let dest = Destination { account: "bot".into(), chat: "chat".into(), owner: "owner".into() };
        let allow = [dest.owner.clone()];
        let id = store.add_interval(dest.clone(), Interval::new(100, 60).unwrap(), "news", 100).unwrap();
        assert!(store.claim(100, 0, &dest.account, &allow).unwrap().is_none());
        assert_eq!(store.claim(160, 0, &dest.account, &allow).unwrap().unwrap().1, 160);
        assert!(store.claim(220, 0, &dest.account, &allow).unwrap().is_none());
        assert!(store.status(id, 160, Status::Sending, None).unwrap());
        assert!(store.claim(280, 0, &dest.account, &allow).unwrap().is_none());
        assert!(store.status(id, 160, Status::Sent, None).unwrap());
        store.record_missed(400, 401, &dest.account, &allow).unwrap();
        let state: serde_json::Value = serde_json::from_slice(&fs::read(&store.0).unwrap()).unwrap();
        let history = state["jobs"][0]["history"].as_array().unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0]["occurrence"], 400);
        assert!(store.claim(400, 401, &dest.account, &allow).unwrap().is_none());
        assert_eq!(store.claim(460, 401, &dest.account, &allow).unwrap().unwrap().1, 460);
    }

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
        assert!(restarted.claim(due + DAY, 1, &dest.account, &allow).unwrap().is_none());
        assert_eq!(restarted.claim(due + DAY, due + 10, &dest.account, &allow).unwrap().unwrap().1, due + DAY);
        assert!(!restarted.status(id, due, Status::Failed, None).unwrap());
        assert!(restarted.history(id, Some(&dest), due + DAY).unwrap().contains("interrupted"));
        let different_room = Destination { chat: "!elsewhere:x".into(), ..dest.clone() };
        assert!(!restarted.list(Some(&different_room), due).unwrap().contains("Find news"));
        assert!(restarted.cancel(id, Some(&different_room)).is_err());
        restarted.cancel(id, Some(&dest)).unwrap();
        assert!(!restarted.active(id).unwrap());
        assert!(!restarted.status(id, due + DAY, Status::Sent, None).unwrap());
        let _ = fs::remove_dir_all(base);
    }
}

#[cfg(test)]
mod interval_tests {
    use super::Interval;

    #[test]
    fn anchored_boundaries_and_extremes() {
        let i = Interval::new(100, 10).unwrap();
        assert_eq!(i.latest(99), None);
        assert_eq!(i.next(99), Some(100));
        assert_eq!(i.latest(100), Some(100));
        assert_eq!(i.next(100), Some(110));
        assert_eq!(i.latest(119), Some(110));
        assert_eq!(i.next(119), Some(120));
        let extreme = Interval::new(i64::MIN, 3).unwrap();
        assert_eq!(extreme.latest(i64::MAX), Some(i64::MAX));
        assert_eq!(extreme.next(i64::MAX), None);
    }

    #[test]
    fn validates_and_round_trips() {
        assert!(Interval::new(0, 0).is_err());
        assert!(serde_json::from_str::<Interval>(r#"{"anchor":0,"seconds":-1}"#).is_err());
        let i = Interval::new(-5, 60).unwrap();
        assert_eq!(serde_json::from_str::<Interval>(&serde_json::to_string(&i).unwrap()).unwrap(), i);
    }
}
