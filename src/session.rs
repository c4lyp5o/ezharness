//! Sessions and legacy session paths. Native archives and resume projections
//! are stored in the profile SQLite database. Includes shared date helpers.
use crate::paths::Paths;
use crate::native_memory as store;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{File, OpenOptions, TryLockError};

use crate::os::OpenOptionsExt;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    #[default]
    Pending,
    InProgress,
    Done,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Todo {
    pub content: String,
    #[serde(default)]
    pub status: TodoStatus,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Meta {
    pub id: String,
    #[serde(default = "owner_audience")]
    pub audience: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub created: u64,
    #[serde(default)]
    pub updated: u64,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub turns: usize,
    /// Compacted summary of earlier turns (goes into the system prompt).
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub todos: Vec<Todo>,
    #[serde(default)]
    pub tokens_in: u64,
    #[serde(default)]
    pub tokens_out: u64,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub usage_by_model: std::collections::BTreeMap<String, crate::llm::RunUsage>,
    /// The turn that runs. If nothing runs, it was cut off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unfinished: Option<Unfinished>,
    /// Files edited since the project's check last ran.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unchecked: Vec<std::path::PathBuf>,
    /// Tool calls that were cut off, so they may have done their work. They ask
    /// before they run again, until the user allows one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cut_off: Vec<Value>,
    /// The task that the user gave last, when the safety check answered for them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alone: Option<Alone>,
}

/// A task that the agent works on by itself.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Alone {
    /// How often it went on after it was cut off.
    pub resumed: u32,
}

/// How far a turn is, besides its messages.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Unfinished {
    /// The tool call that runs.
    pub call: Option<String>,
    /// For an edit: the hash of the file before it.
    pub before: Option<String>,
    /// It waits for the user's approval.
    pub asking: bool,
    /// The user was told that it was cut off.
    pub told: bool,
}

fn owner_audience() -> String { store::OWNER.into() }

impl Meta {
    pub fn new(model: &str) -> Self {
        let t = now();
        Meta { id: new_id(), audience: owner_audience(), created: t, updated: t, model: model.to_string(), ..Default::default() }
    }

    pub fn add_usage(&mut self, model: &str, used: &crate::llm::RunUsage) {
        let total = used.combined();
        self.tokens_in += total.input;
        self.tokens_out += total.output;
        if total.attempts > 0 {
            self.usage_by_model.entry(model.to_string()).or_default().accumulate(used);
        }
    }

    /// The session's tokens in one line, with how much of the input the
    /// provider's prompt cache served: a low share after a switch of model or
    /// proxy means the cache stopped working. `None` before any are counted.
    pub fn usage_line(&self) -> Option<String> {
        use crate::llm::tokens_short;
        if self.tokens_in + self.tokens_out == 0 {
            return None;
        }
        let mut line = format!("{} in · {} out", tokens_short(self.tokens_in), tokens_short(self.tokens_out));
        let (mut cached, mut of, mut compaction, mut delegated) = (0, 0, 0, 0);
        for used in self.usage_by_model.values() {
            for bucket in [used.chat, used.compaction, used.delegated] {
                if let Some(read) = bucket.cache_read {
                    (cached, of) = (cached + read, of + bucket.input);
                }
            }
            compaction += used.compaction.input + used.compaction.output;
            delegated += used.delegated.input + used.delegated.output;
        }
        line.push_str(&match (cached * 100).checked_div(of) {
            Some(share) => format!(" · {share}% of input from cache"),
            None => " · cache not reported".into(),
        });
        for (label, n) in [("compaction", compaction), ("delegates", delegated)] {
            if n > 0 {
                line.push_str(&format!(" · {label} {}", tokens_short(n)));
            }
        }
        Some(line)
    }
}

#[cfg(test)]
mod usage_tests {
    use super::*;
    use crate::llm::{RunUsage, Usage};

    #[test]
    fn the_usage_line_says_how_much_the_cache_served() {
        let mut meta = Meta::default();
        assert_eq!(meta.usage_line(), None);
        let mut used = RunUsage::default();
        used.chat = Usage { attempts: 2, reported: 2, input: 10_000, output: 500, cache_read: Some(8_000), ..Default::default() };
        used.compaction = Usage { attempts: 1, reported: 1, input: 2_000, output: 300, cache_read: Some(0), ..Default::default() };
        used.delegated = Usage { attempts: 1, reported: 1, input: 4_000, output: 200, ..Default::default() };
        meta.add_usage("m", &used);
        // 8k of the 12k input that reported its cache; the delegate's didn't.
        assert_eq!(meta.usage_line().unwrap(), "16k in · 1k out · 66% of input from cache · compaction 2k · delegates 4k");
        let mut plain = Meta::default();
        let mut used = RunUsage::default();
        used.chat = Usage { attempts: 1, reported: 1, input: 900, output: 90, ..Default::default() };
        plain.add_usage("m", &used);
        assert_eq!(plain.usage_line().unwrap(), "900 in · 90 out · cache not reported");
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Clone, Copy, Debug)]
pub struct Tm {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub min: u32,
    pub sec: u32,
    pub wday: u32,
}

pub fn local(ts: u64) -> Tm {
    let t = ts as libc::time_t;
    // SAFETY: localtime_r writes into the zeroed tm we own; both pointers are valid.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        crate::os::localtime_r(&t, &mut tm);
    }
    Tm { year: tm.tm_year + 1900, month: (tm.tm_mon + 1) as u32, day: tm.tm_mday as u32, hour: tm.tm_hour as u32, min: tm.tm_min as u32, sec: tm.tm_sec as u32, wday: tm.tm_wday as u32 }
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

pub fn fmt_datetime(ts: u64) -> String {
    let t = local(ts);
    format!("{:04}-{:02}-{:02} {:02}:{:02}", t.year, t.month, t.day, t.hour, t.min)
}

/// For other programs: `2026-12-13T05:26:54Z`.
pub fn fmt_utc(ts: u64) -> String {
    let t = ts as libc::time_t;
    // SAFETY: gmtime_r writes into the zeroed tm we own; both pointers are valid.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        crate::os::gmtime_r(&t, &mut tm);
    }
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

pub fn fmt_date_long(ts: u64) -> String {
    let t = local(ts);
    format!("{}, {} {} {}", DAYS[t.wday as usize % 7], t.day, MONTHS[(t.month as usize + 11) % 12], t.year)
}

pub fn ago(ts: u64) -> String {
    let n = now();
    let d = n.saturating_sub(ts);
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", d / 60),
        3600..=86_399 => format!("{}h ago", d / 3600),
        86_400..=172_799 => "yesterday".into(),
        _ => {
            let t = local(ts);
            if local(n).year == t.year { format!("{} {}", MONTHS[(t.month as usize + 11) % 12], t.day) } else { format!("{} {} {}", MONTHS[(t.month as usize + 11) % 12], t.day, t.year) }
        }
    }
}

pub fn new_id() -> String {
    let ts = now();
    let t = local(ts);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let salt = (nanos ^ std::process::id().wrapping_mul(2_654_435_761)) & 0xffff;
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}-{salt:04x}", t.year, t.month, t.day, t.hour, t.min, t.sec)
}

#[cfg(test)]
pub fn save(p: &Paths, meta: &Meta, messages: &[Value]) -> Result<(), String> {
    store::save(p, meta, Some(messages), store::Save::Snapshot)
}

pub struct Claim(File);

impl Drop for Claim {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(crate) fn lock_file(dir: &std::path::Path, id: &str) -> Result<Claim, String> {
    if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')) {
        return Err("invalid session ID".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("session lock: {e}"))?;
    let file = OpenOptions::new().write(true).create(true).truncate(false).mode(0o600)
        .custom_flags(crate::os::O_NOFOLLOW | crate::os::O_NONBLOCK).open(dir.join(format!("{id}.lock")))
        .map_err(|e| format!("session lock: {e}"))?;
    if !file.metadata().is_ok_and(|meta| meta.is_file()) {
        return Err("session lock requires a regular file".into());
    }
    for delay in [100, 200, 0] {
        match file.try_lock() {
            Ok(()) => return Ok(Claim(file)),
            Err(TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(delay)),
            Err(e) => return Err(format!("session lock: {e}")),
        }
    }
    Err("this conversation is being worked on somewhere else (in a terminal or a chat). Wait until it's done, or stop it there. You can also start a new one".into())
}

pub fn claim(p: &Paths, id: &str) -> Result<Claim, String> {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(p.root.as_os_str().as_encoded_bytes());
    let root: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    lock_file(&p.home.join("session-locks").join(root), id)
}

pub fn legacy_claim(p: &Paths, id: &str) -> Result<Claim, String> {
    lock_file(&p.sessions(), id)
}

#[cfg(test)]
pub fn load(p: &Paths, id: &str) -> Result<(Meta, Vec<Value>), String> {
    let (meta, msgs, _) = load_scoped(p, id, store::OWNER, None)?;
    Ok((meta, msgs))
}

pub fn load_scoped(p: &Paths, id: &str, audience: &str, room: Option<&str>) -> Result<(Meta, Vec<Value>, i64), String> {
    store::import(p, id, audience, room)?;
    store::load(p, id, audience)
}

#[cfg(all(test, unix))]
pub fn cut_off(p: &Paths, id: &str) -> bool {
    store::load(p,id,store::OWNER).ok().and_then(|(m,_,_)| m.unfinished)
        .is_some_and(|u| !u.told) && claim(p,id).is_ok()
}

pub fn list(p: &Paths) -> Vec<Meta> {
    list_scoped(p, store::OWNER)
}

pub fn list_scoped(p: &Paths, audience: &str) -> Vec<Meta> {
    if audience == store::OWNER {
        // What couldn't be imported is in `ezharness memory status`.
        let _ = store::import_all(p);
    }
    match store::list(p, audience) {
        Ok(sessions) => sessions.into_iter().filter(|m| m.turns > 0).collect(),
        Err(e) => {
            eprintln!("{e}");
            Vec::new()
        }
    }
}

/// Find a session by id, id prefix, or 1-based position in `list`.
pub fn resolve(p: &Paths, q: &str) -> Option<Meta> {
    resolve_scoped(p, q, store::OWNER)
}

pub fn resolve_scoped(p: &Paths, q: &str, audience: &str) -> Option<Meta> {
    let all = list_scoped(p, audience);
    let q = q.trim();
    if q.is_empty() {
        return all.into_iter().next();
    }
    if let Ok(n) = q.parse::<usize>()
        && n >= 1 && n <= all.len() && q.len() < 4 {
            return all.into_iter().nth(n - 1);
        }
    all.iter().find(|m| m.id == q).cloned().or_else(|| all.into_iter().find(|m| m.id.starts_with(q) || m.id.ends_with(q)))
}

pub fn title_from(prompt: &str) -> String {
    let line = prompt.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("untitled");
    let mut t: String = line.chars().take(72).collect();
    if line.chars().count() > 72 {
        t.push('…');
    }
    t
}

pub(crate) fn text_of(m: &Value) -> String {
    match &m["content"] {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

#[cfg(test)]
pub fn search(p: &Paths, query: &str, exclude: &str, limit: usize) -> String {
    store::search(p, store::OWNER, query, exclude, limit, Default::default(), store::Order::Best).unwrap_or_else(|e| e)
}

/// A condensed transcript: user messages and assistant replies, clipped.
#[cfg(test)]
pub fn transcript(p: &Paths, id: &str, max_chars: usize) -> Result<String, String> {
    transcript_scoped(p, id, max_chars, store::OWNER)
}

pub fn transcript_scoped(p: &Paths, id: &str, max_chars: usize, audience: &str) -> Result<String, String> {
    let meta = resolve_scoped(p, id, audience).ok_or_else(|| format!("no session {id:?}"))?;
    let msgs = store::archive(p, &meta.id, audience)?;
    let mut out = format!("session {} — {:?}, {} turn(s), last active {}\n", meta.id, meta.title, meta.turns, fmt_datetime(meta.updated));
    if !meta.summary.trim().is_empty() {
        out.push_str(&format!("\n[summary of compacted turns]\n{}\n", meta.summary.trim()));
    }
    for m in &msgs {
        let role = m["role"].as_str().unwrap_or("");
        let text = text_of(m);
        match role {
            "user" => out.push_str(&format!("\n▶ user: {}\n", clip(&text, 1200))),
            "assistant" if !text.trim().is_empty() => out.push_str(&format!("◀ assistant: {}\n", clip(&text, 1500))),
            "assistant" => {
                let names: Vec<&str> = m["tool_calls"].as_array().into_iter().flatten().filter_map(|c| c["function"]["name"].as_str()).collect();
                if !names.is_empty() {
                    out.push_str(&format!("  (tools: {})\n", names.join(", ")));
                }
            }
            _ => {}
        }
        if out.len() > max_chars {
            out.truncate(floor_char(&out, max_chars));
            out.push_str("\n…[transcript truncated]");
            break;
        }
    }
    Ok(out)
}

pub fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut t: String = s.chars().take(max).collect();
    t.push('…');
    t
}

pub fn floor_char(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn save_load_list_search() {
        let base = std::env::temp_dir().join(format!("ezh-sess-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let p = Paths::new(base.join("home"), base.join("ws"));
        p.ensure().unwrap();
        let mut m = Meta::new("model-x");
        m.title = "fix the parser".into();
        m.turns = 1;
        let msgs = vec![json!({"role":"system","content":"sys"}), json!({"role":"user","content":"the tokenizer drops unicode quotes"}), json!({"role":"assistant","content":"Fixed in src/lex.rs by normalising quotes."})];
        save(&p, &m, &msgs).unwrap();
        let (m2, msgs2) = load(&p, &m.id).unwrap();
        assert_eq!(m2.title, "fix the parser");
        assert_eq!(msgs2.len(), 2, "system message is not stored");
        assert_eq!(list(&p).len(), 1);
        assert_eq!(resolve(&p, "1").unwrap().id, m.id);
        assert_eq!(resolve(&p, &m.id[..8]).unwrap().id, m.id);
        let r = search(&p, "unicode quotes", "", 5);
        assert!(r.contains("tokenizer") && r.contains(&m.id), "{r}");
        assert!(search(&p, "unicode", &m.id, 5).contains("no past session"));
        assert!(transcript(&p, &m.id, 10_000).unwrap().contains("normalising quotes"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn ids_and_titles() {
        let id = new_id();
        assert_eq!(id.len(), "20261210-031502-ab12".len());
        assert_eq!(title_from("\n  hello world\nmore"), "hello world");
        assert!(title_from(&"x".repeat(100)).ends_with('…'));
        assert!(!fmt_date_long(now()).is_empty());
        assert_eq!(ago(now()), "just now");
    }
}

#[cfg(test)]
#[test]
#[ignore = "synthetic native-memory performance probe"]
fn memory_storage_benchmark() {
    use serde_json::json;
    use std::time::Instant;

    for turns in [1_000, 10_000] {
        let root = std::env::temp_dir().join(format!("ezh-storage-{}-{}", std::process::id(), new_id()));
        let p = Paths::new(root.join("home"), root.join("repo"));
        p.ensure().unwrap();
        let mut meta = Meta::new("fixture");
        meta.turns = turns;
        let mut messages = Vec::new();
        for i in 0..turns {
            messages.push(json!({"role":"user", "content":format!("Synthetic task {i}")}));
            messages.push(json!({"role":"assistant", "content":format!("Fixture result E{i:05}. {}", "x".repeat(128))}));
        }
        save(&p, &meta, &messages).unwrap();
        let mut append = Vec::new();
        let mut resume = Vec::new();
        let mut lookup = Vec::new();
        let project = store::active_project(&p, &crate::rt::Controls::new(crate::config::Mode::Plan)).unwrap();
        for i in 0..25 {
            let previous = messages.len();
            let message = json!({"role":"user", "content":format!("New task {i}")});
            let event = store::Event::new("user", message.clone());
            messages.push(message);
            let start = Instant::now();
            store::save(&p, &meta, Some(&messages), store::Save::Step {
                events: &[event], new_turn: true, project, from: Some(previous), finished: Some(true),
            }).unwrap();
            append.push(start.elapsed().as_secs_f64()*1000.);
            let start = Instant::now();
            std::hint::black_box(load(&p, &meta.id).unwrap());
            resume.push(start.elapsed().as_secs_f64()*1000.);
            let start = Instant::now();
            assert!(search(&p, "E00123", "", 6).contains("E00123"));
            lookup.push(start.elapsed().as_secs_f64()*1000.);
        }
        let stats = |mut sample: Vec<f64>| {
            sample.sort_by(f64::total_cmp);
            json!({"p50":sample[12], "p95":sample[23]})
        };
        println!("{}", json!({"turns":turns,"append_ms":stats(append),"resume_ms":stats(resume),"search_ms":stats(lookup)}));
        std::fs::remove_dir_all(root).unwrap();
    }
}
