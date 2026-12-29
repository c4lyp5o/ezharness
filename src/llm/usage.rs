//! Token accounting reported at the end of a run.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub attempts: u64,
    pub reported: u64,
    pub input: u64,
    pub output: u64,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub reasoning: Option<u64>,
}
fn add_optional(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    a.or(b).map(|_| a.unwrap_or_default().saturating_add(b.unwrap_or_default()))
}

impl Usage {
    pub fn accumulate(&mut self, other: Usage) {
        self.attempts += other.attempts;
        self.reported += other.reported;
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cache_read = add_optional(self.cache_read, other.cache_read);
        self.cache_write = add_optional(self.cache_write, other.cache_write);
        self.reasoning = add_optional(self.reasoning, other.reasoning);
    }
    pub fn observe(&mut self, s: Usage) {
        self.reported = self.reported.max(s.reported);
        self.input = self.input.max(s.input);
        self.output = self.output.max(s.output);
        self.cache_read = self.cache_read.max(s.cache_read);
        self.cache_write = self.cache_write.max(s.cache_write);
        self.reasoning = self.reasoning.max(s.reasoning);
    }
    pub fn is_zero(&self) -> bool { *self == Self::default() }
}
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct RunUsage {
    pub chat: Usage,
    pub compaction: Usage,
    pub delegated: Usage,
    #[serde(skip)]
    last_prompt: u64,
}
impl RunUsage {
    pub fn accumulate(&mut self, other: &Self) {
        self.chat.accumulate(other.chat);
        self.compaction.accumulate(other.compaction);
        self.delegated.accumulate(other.delegated);
    }

    pub fn combined(&self) -> Usage {
        let mut total = self.chat;
        total.accumulate(self.compaction);
        total.accumulate(self.delegated);
        total
    }

    #[cfg(test)]
    pub fn last_prompt(&self) -> Option<u64> { (self.last_prompt > 0).then_some(self.last_prompt) }
    pub fn note_prompt(&mut self, n: u64) { if n > 0 { self.last_prompt = n; } }
}
pub fn usage_snapshot(v: &Value) -> Usage {
    let u = &v["usage"];
    if !u.is_object() { return Usage::default(); }
    let first = |paths: &[&[&str]]| paths.iter().find_map(|p| p.iter().fold(u, |acc, k| &acc[*k]).as_u64());
    let cache_read = first(&[&["prompt_tokens_details", "cached_tokens"], &["cache_read_input_tokens"], &["prompt_cache_hit_tokens"], &["input_tokens_details", "cached_tokens"]]);
    let cache_write = first(&[&["cache_creation_input_tokens"], &["prompt_tokens_details", "cache_write_tokens"], &["prompt_tokens_details", "cache_creation_tokens"]]);
    let raw_input = first(&[&["prompt_tokens"], &["input_tokens"]]);
    let output = first(&[&["completion_tokens"], &["output_tokens"]]);
    let reported = u64::from(raw_input.is_some() && output.is_some());
    let anthropic_split = u.get("prompt_tokens").is_none() && u.get("input_tokens").is_some() && u.get("input_tokens_details").is_none() && (u.get("cache_read_input_tokens").is_some() || u.get("cache_creation_input_tokens").is_some());
    let raw_input = raw_input.unwrap_or_default();
    let cached = cache_read.unwrap_or_default();
    let input = if anthropic_split {
        raw_input.saturating_add(cached).saturating_add(cache_write.unwrap_or_default())
    } else { raw_input.max(cached) };
    Usage { attempts: 0, reported, input, output: output.unwrap_or_default(), cache_read, cache_write, reasoning: first(&[&["completion_tokens_details", "reasoning_tokens"], &["output_tokens_details", "reasoning_tokens"]]) }
}
pub fn tokens_short(n: u64) -> String { if n >= 1000 { format!("{}k", n.saturating_add(500) / 1000) } else { n.to_string() } }
pub fn context_label(tokens: usize) -> String {
    if tokens >= 1_000_000 && tokens.is_multiple_of(1_000_000) { format!("{}m", tokens / 1_000_000) }
    else if tokens.is_multiple_of(1_000) { format!("{}k", tokens / 1_000) } else { tokens.to_string() }
}
pub fn format_usage(used: Usage) -> String {
    let mut line = format!("{} in / {} out", used.input, used.output);
    // Left out is what the endpoint didn't say. A zero is one that it did.
    for (what, n) in [("cache read", used.cache_read), ("cache write", used.cache_write), ("reasoning", used.reasoning)] {
        if let Some(n) = n { line.push_str(&format!(" · {what} {n}")); }
    }
    if used.reported < used.attempts {
        line.push_str(&format!(" · usage reported for {}/{} requests", used.reported, used.attempts));
    }
    line
}
pub fn stats(rounds: usize, took: Duration, used: RunUsage) -> String {
    let secs = took.as_secs();
    let time = if secs >= 60 { format!("{}m {}s", secs / 60, secs % 60) } else { format!("{:.1}s", took.as_secs_f64()) };
    let rounds = match rounds { 0 => "no tool rounds".to_string(), 1 => "1 round".to_string(), n => format!("{n} rounds") };
    let mut line = format!("{rounds} · {time}");
    if !used.chat.is_zero() { line.push_str(&format!(" · {}", format_usage(used.chat))); }
    if !used.compaction.is_zero() { line.push_str(&format!(" · compaction {}", format_usage(used.compaction))); }
    if !used.delegated.is_zero() { line.push_str(&format!(" · delegates {}", format_usage(used.delegated))); }
    if used.combined().reported == 0 { line.push_str(" · token totals unavailable"); }
    line
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn snapshot_reads_cache_fields() {
        let u = usage_snapshot(&json!({"usage": {"prompt_tokens": 1000, "completion_tokens": 200, "prompt_tokens_details": {"cached_tokens": 400}, "completion_tokens_details": {"reasoning_tokens": 50}}}));
        assert_eq!((u.input, u.output, u.cache_read, u.reasoning, u.input + u.output), (1000, 200, Some(400), Some(50), 1200));
    }
    #[test]
    fn split_cache_usage_preserves_unknown_and_zero() {
        let split = usage_snapshot(&json!({"usage": {
            "input_tokens": 30, "output_tokens": 8, "cache_read_input_tokens": 0,
            "cache_creation_input_tokens": 70
        }}));
        assert_eq!((split.reported, split.input, split.output), (1, 100, 8));
        assert_eq!((split.cache_read, split.cache_write, split.reasoning), (Some(0), Some(70), None));
        assert_eq!(usage_snapshot(&json!({"usage": {}})), Usage::default());
    }

    #[test]
    fn last_prompt_tracks_newest() {
        let mut r = RunUsage::default();
        assert_eq!(r.last_prompt(), None);
        r.note_prompt(1234);
        assert_eq!(r.last_prompt(), Some(1234));
    }
}
