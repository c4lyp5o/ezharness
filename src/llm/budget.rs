//! Context-window limits and `EZHARNESS_AI_CONTEXT` / `EZHARNESS_AI_COMPACT_AT` parsing.
use crate::checker::{Deed, Rule};
use crate::config::AiConfig;
pub const DEFAULT_CONTEXT: usize = 200_000;
pub const DEFAULT_COMPACT_AT: usize = 90;
const MIN_CONTEXT: usize = 16_000;
const MAX_CONTEXT: usize = 2_000_000;
pub const MIN_COMPACT_AT: usize = 10;
pub const MAX_COMPACT_AT: usize = 95;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub context: usize,
    /// Compact once the prompt is estimated (or reported) above this many tokens.
    pub compact_tokens: usize,
}

impl Limits {
    pub fn new(context: usize, compact_at: usize) -> Self {
        let context = context.clamp(MIN_CONTEXT, MAX_CONTEXT);
        let reserve = (context / 8).min(32_000);
        let at = context * compact_at.clamp(MIN_COMPACT_AT, MAX_COMPACT_AT) / 100;
        Self { context, compact_tokens: at.min(context - reserve).max(MIN_CONTEXT / 2) }
    }
    /// The configured window, or the one an ezllm gateway declares for the
    /// model when the user set none.
    pub fn of(cfg: &AiConfig) -> Self {
        Self::new(super::ezllm::context(cfg), cfg.compact_at)
    }
}

pub fn parse_context(raw: &str) -> Option<usize> {
    let s = raw.trim().to_ascii_lowercase().replace(['_', ','], "");
    let (digits, unit) = match s.strip_suffix('k') {
        Some(d) => (d, 1_000usize),
        None => match s.strip_suffix('m') {
            Some(d) => (d, 1_000_000usize),
            None => (s.as_str(), 1usize),
        },
    };
    let n = digits.trim().parse::<usize>().ok()?.checked_mul(unit)?;
    (n > 0).then(|| n.clamp(MIN_CONTEXT, MAX_CONTEXT))
}

pub fn parse_compact_at(raw: &str) -> Option<usize> {
    let s = raw.trim();
    let (num, percent) = match s.strip_suffix('%') {
        Some(n) => (n.trim(), true),
        None => (s, false),
    };
    let v: f64 = num.parse().ok().filter(|v: &f64| v.is_finite())?;
    let pct = if percent || v > 1.0 { v } else { v * 100.0 }.round();
    (MIN_COMPACT_AT as f64..=MAX_COMPACT_AT as f64).contains(&pct).then_some(pct as usize)
}

/// An estimate-based token ceiling for all requests in one turn.
pub struct TurnBudget {
    grant: u64,
    allowed: u64,
    spent: u64,
    stopped: bool,
}

impl TurnBudget {
    pub fn new(limit: Option<u64>) -> Self {
        let grant = limit.unwrap_or(0);
        Self { grant, allowed: grant, spent: 0, stopped: false }
    }

    pub fn reserve(&mut self, t: &super::Turn, body: &serde_json::Value) -> Result<u64, String> {
        if self.grant == 0 {
            return Ok(0);
        }
        let error = "turn token budget reached. Resume with a new message or raise the budget";
        if self.stopped { return Err(error.into()); }
        let output = body["max_completion_tokens"].as_u64().or(body["max_tokens"].as_u64()).unwrap_or(4_096);
        let reserve = ((body.to_string().len() as u64).saturating_mul(2) / 7).saturating_add(output);
        let needed = self.spent.saturating_add(reserve);
        if needed > self.allowed {
            if t.ctl.cancelled() {
                return Err("cancelled".into());
            }
            if !t.interactive {
                self.stopped = true;
                return Err(error.into());
            }
            let ctx = crate::tools::ToolCtx { rt: &t.rt, cfg: &t.cfg, ctl: &t.ctl, tx: &t.tx,
                call_id: "turn-budget", depth: 0, interactive: true, plugins: &t.plugins };
            let next = needed.max(self.allowed.saturating_add(self.grant));
            let decision = crate::tools::ask(&ctx, Deed::other("extend the token budget", "", Rule::Never("it's your limit".into())), "Extend this turn's token budget?",
                format!("Accounted usage: {} tokens. Estimated next request: {reserve}. Proposed turn limit: {next}.", self.spent),
                "The next model request would exceed the current estimate-based turn limit.".into(), vec![], None, None);
            if decision.is_err() {
                self.stopped = true;
                return Err(if t.ctl.cancelled() { "cancelled".into() } else { error.into() });
            }
            self.allowed = next;
        }
        self.spent = needed;
        Ok(reserve)
    }

    fn left(&self) -> u64 {
        self.allowed.saturating_sub(self.spent)
    }

    /// Is there enough for one more request with these messages, and then one
    /// for the answer, with whatever the first one finds?
    pub fn another_round(&self, msgs: &[serde_json::Value]) -> bool {
        self.left() >= super::context::estimate_tokens(msgs) as u64 * 2 + 16_000
    }

    /// Shorten what the tools found, so that the answer fits in what's left.
    pub fn make_fit(&self, msgs: &mut [serde_json::Value], output: usize) {
        // As `reserve` counts it, with some room for the rest of the request.
        let room = (self.left().saturating_sub(output as u64 + 1_000) as usize).saturating_mul(7) / 2;
        let length = |m: &serde_json::Value| m.to_string().len();
        let total: usize = msgs.iter().map(length).sum();
        let (count, found) = msgs.iter().filter(|m| m["role"] == "tool").fold((0, 0), |(n, sum), m| (n + 1, sum + length(m)));
        if self.grant == 0 || total <= room || count == 0 {
            return;
        }
        let each = room.saturating_sub(total - found) / count;
        for m in msgs.iter_mut().filter(|m| m["role"] == "tool") {
            // Quotes and line breaks take more space in JSON than in the text.
            while length(m) > each {
                let text = m["content"].as_str().unwrap_or_default();
                let keep = crate::session::floor_char(text, text.len() * 4 / 5);
                if keep < 100 {
                    break;
                }
                m["content"] = serde_json::json!(text[..keep]);
            }
        }
    }

    /// The model refused this request, so nothing was used.
    pub fn refused(&mut self, reserve: u64) {
        self.spent = self.spent.saturating_sub(reserve);
    }

    pub fn settle(&mut self, reserve: u64, before: super::Usage, after: super::Usage) {
        if reserve > 0 && after.reported > before.reported {
            let actual = after.input.saturating_sub(before.input).saturating_add(after.output.saturating_sub(before.output));
            self.spent = self.spent.saturating_sub(reserve).saturating_add(actual);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unattended_budget_charges_unmetered_attempts_and_stops() {
        let (rt, ctl, base) = crate::tools::tests::test_rt("turn-budget");
        let (tx, _rx) = std::sync::mpsc::channel();
        let turn = crate::llm::Turn { cfg: AiConfig::default(), plugins: rt.plugins.current(), rt: std::sync::Arc::new(rt),
            ctl, tx, interactive: false, hooks: Default::default() };
        let body = serde_json::json!({"max_tokens": 100, "messages": []});
        let mut budget = TurnBudget::new(Some(200));
        let zero = crate::llm::Usage::default();
        let first = budget.reserve(&turn, &body).unwrap();
        budget.settle(first, zero, crate::llm::Usage { input: 10, output: 10, reported: 1, ..zero });
        // A refusal costs nothing, however often.
        for _ in 0..5 {
            let r = budget.reserve(&turn, &body).unwrap();
            budget.refused(r);
        }
        assert!(budget.reserve(&turn, &body).is_ok());
        assert!(budget.reserve(&turn, &body).is_err());
        assert!(budget.reserve(&turn, &serde_json::json!({"max_tokens":1})).is_err());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn parsing() {
        assert_eq!(parse_context("200k"), Some(200_000));
        assert_eq!(parse_context("1M"), Some(1_000_000));
        assert_eq!(parse_context("42"), Some(16_000));
        assert_eq!(parse_context("99999999"), Some(MAX_CONTEXT));
        assert_eq!(parse_context(""), None);
        assert_eq!(parse_compact_at("0.9"), Some(90));
        assert_eq!(parse_compact_at("90%"), Some(90));
        assert_eq!(parse_compact_at("5%"), None);
    }
    #[test]
    fn limits_leave_room_for_the_reply() {
        let l = Limits::new(200_000, 95);
        assert!(l.compact_tokens <= 200_000 - 25_000);
        assert!(Limits::new(1_000_000, 85).compact_tokens == 850_000);
        assert!(Limits::new(16_000, 90).compact_tokens >= 8_000);
    }
}
