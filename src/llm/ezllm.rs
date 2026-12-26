//! When the model endpoint is an ezllm gateway, ezharness uses what it knows:
//! the model's context window and effort levels, an id for every request, and
//! what a conversation has cost. Against any other endpoint nothing here sends
//! a byte beyond one handshake, and the agent works as before.
//! The wire is ezllm's docs/API.md, "Apps that know ezllm".
use crate::config::AiConfig;
use crate::rt::lock;
use serde_json::Value;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The response header that carries ezllm's id for a request.
pub const CALL_HEADER: &str = "x-ezllm-call";
/// The response header that says what the API key has left under its caps.
pub const BUDGET_HEADER: &str = "x-ezllm-budget";

/// What the gateway said about itself and the models this key may use.
#[derive(Debug, Default)]
pub struct Ezllm {
    pub version: String,
    /// The API key's name on the gateway.
    pub client: String,
    pub cards: HashMap<String, Card>,
}

/// One model or combo, as ezllm describes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Card {
    /// The context window the operator declared; None when not set.
    pub context: Option<usize>,
    /// The effort levels ezllm learned the model takes; None when unknown.
    pub efforts: Option<Vec<String>>,
    /// The model can't run without reasoning.
    pub effort_required: bool,
    /// It runs on a subscription bridge: slower to start, no provider request id.
    pub bridge: bool,
}

/// What a conversation has cost so far.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spent {
    pub calls: u64,
    /// None when no call had a price.
    pub usd: Option<f64>,
}

/// What the key has left, from `X-Ezllm-Budget`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Left {
    pub usd: Option<f64>,
    pub tokens: Option<u64>,
}

type Key = (String, u64);

/// One answer per endpoint and key for the life of the process: the handshake
/// costs one request, and a plain endpoint is not asked again.
static FOUND: Mutex<Vec<(Key, Option<Arc<Ezllm>>)>> = Mutex::new(Vec::new());

fn key(cfg: &AiConfig) -> Key {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    cfg.api_key.hash(&mut h);
    (cfg.base_url.trim_end_matches('/').to_string(), h.finish())
}

/// The gateway, if the endpoint is one. Asks once per endpoint and key; the
/// first call waits for the handshake (a few seconds at most).
pub fn found(cfg: &AiConfig) -> Option<Arc<Ezllm>> {
    let k = key(cfg);
    if let Some((_, v)) = lock(&FOUND).iter().find(|(c, _)| *c == k) {
        return v.clone();
    }
    // No answer at all (the endpoint is down) is asked again next time.
    let v = detect(cfg)?.map(Arc::new);
    let mut found = lock(&FOUND);
    if !found.iter().any(|(c, _)| *c == k) {
        found.push((k, v.clone()));
    }
    v
}

/// The gateway, if the handshake already found one. Never waits.
pub fn known(cfg: &AiConfig) -> Option<Arc<Ezllm>> {
    let k = key(cfg);
    lock(&FOUND).iter().find(|(c, _)| *c == k).and_then(|(_, v)| v.clone())
}

/// The card, if the handshake already happened. Never waits.
pub fn known_card(cfg: &AiConfig) -> Option<Card> {
    known(cfg)?.cards.get(&cfg.model).cloned()
}

/// The model's context window: the one the user set, else the one ezllm
/// declares for it, else the default.
pub fn context(cfg: &AiConfig) -> usize {
    if cfg.context_set {
        return cfg.context;
    }
    known_card(cfg).and_then(|c| c.context).unwrap_or(cfg.context)
}

/// `ezllm 2.7.0 · key acme`, for a status. None when the endpoint isn't ezllm,
/// or hasn't answered yet.
pub fn label(cfg: &AiConfig) -> Option<String> {
    let ez = known(cfg)?;
    let key = if ez.client.is_empty() { String::new() } else { format!(" · key {}", ez.client) };
    Some(format!("ezllm {}{key}", ez.version))
}

/// For tests: a gateway that the handshake already found, with one model that
/// takes low and high. The configuration for it, with this effort set.
#[cfg(test)]
pub fn learned(tag: &str, effort: &str) -> AiConfig {
    let cfg = AiConfig { base_url: format!("http://{tag}.invalid/v1"), model: tag.into(), reasoning_effort: Some(effort.into()), ..AiConfig::default() };
    let card = Card { efforts: Some(vec!["low".into(), "high".into()]), ..Card::default() };
    let ez = Ezllm { version: "2.7.0".into(), client: "my_app".into(), cards: HashMap::from([(tag.to_string(), card)]) };
    lock(&FOUND).push((key(&cfg), Some(Arc::new(ez))));
    cfg
}

pub fn app() -> String {
    format!("ezharness/{}", env!("CARGO_PKG_VERSION"))
}

thread_local! {
    /// The conversation this thread's model requests belong to. Every agent,
    /// sub-agents included, sets it on the thread it runs on.
    static SESSION: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Model requests made on this thread from now on belong to this conversation.
pub fn enter(session: &str) {
    SESSION.with(|s| *s.borrow_mut() = session.trim().to_string());
}

pub fn session() -> String {
    SESSION.with(|s| s.borrow().clone())
}

/// Labels a request for ezllm: which app sent it, and the conversation it
/// belongs to. Nothing for an endpoint that isn't ezllm.
pub fn tag<B>(req: ureq::RequestBuilder<B>, cfg: &AiConfig) -> ureq::RequestBuilder<B> {
    if known(cfg).is_none() {
        return req;
    }
    let req = req.header("X-Ezllm-App", &app());
    let session = session();
    if session.is_empty() || session.len() > 128 { req } else { req.header("X-Ezllm-Session", &session) }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(4)))
        .http_status_as_error(false)
        .build()
        .into()
}

fn get(cfg: &AiConfig, path: &str) -> Option<(u16, Value)> {
    let url = format!("{}/{path}", cfg.base_url.trim_end_matches('/'));
    let req = super::model_headers(agent().get(&url), cfg);
    let mut resp = req.call().ok()?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().ok()?;
    Some((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

/// Tests' fake models answer only the requests they expect, so the handshake
/// goes only to the ones a test lists here.
#[cfg(test)]
pub static ASKED_IN_TESTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Is the endpoint ezllm? None when it didn't answer at all.
fn detect(cfg: &AiConfig) -> Option<Option<Ezllm>> {
    #[cfg(test)]
    if !lock(&ASKED_IN_TESTS).iter().any(|u| u == cfg.base_url.trim_end_matches('/')) {
        return Some(None);
    }
    let (status, hello) = get(cfg, "ezllm")?;
    if status != 200 || hello["api"].as_u64() != Some(1) {
        return Some(None);
    }
    let mut ez = Ezllm {
        version: hello["ezllm"].as_str().unwrap_or_default().to_string(),
        client: hello["client"].as_str().unwrap_or_default().to_string(),
        cards: HashMap::new(),
    };
    if let Some((200, models)) = get(cfg, "ezllm/models") {
        ez.cards = parse_cards(&models);
    }
    Some(Some(ez))
}

pub fn parse_cards(models: &Value) -> HashMap<String, Card> {
    let mut cards = HashMap::new();
    for m in models["data"].as_array().into_iter().flatten() {
        let Some(id) = m["id"].as_str() else { continue };
        let efforts = m["reasoning"]["values"].as_array().map(|v| v.iter().filter_map(Value::as_str).map(str::to_lowercase).collect::<Vec<_>>()).filter(|v| !v.is_empty());
        cards.insert(id.to_string(), Card {
            context: m["context_size"].as_u64().map(|n| n as usize).filter(|&n| n > 0),
            efforts,
            effort_required: m["reasoning"]["required"].as_bool().unwrap_or(false),
            bridge: m["bridge"].as_bool().unwrap_or(false),
        });
    }
    cards
}

/// Effort levels from least to most. "none" and "off" come before every
/// level, so a model that takes them never gets one by rounding down.
const ORDER: [&str; 8] = ["none", "off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// The effort to send, given the levels the model takes: the one set if it is
/// there, else the nearest one below it, else the lowest one above it. A
/// model that needs reasoning never gets "none" or "off".
pub fn pick_effort(set: &str, takes: &[String], required: bool) -> Option<String> {
    let rank = |e: &str| ORDER.iter().position(|o| o.eq_ignore_ascii_case(e));
    let usable: Vec<&String> = takes.iter().filter(|e| !(required && rank(e).is_some_and(|r| r < 2))).collect();
    if let Some(e) = usable.iter().find(|e| e.eq_ignore_ascii_case(set)) {
        return Some(e.to_string());
    }
    let want = rank(set)?;
    let ranked = |below: bool| usable.iter().filter_map(|e| rank(e).map(|r| (r, *e))).filter(move |(r, _)| if below { *r < want } else { *r > want });
    ranked(true).max_by_key(|(r, _)| *r).or_else(|| ranked(false).min_by_key(|(r, _)| *r)).map(|(_, e)| e.clone())
}

/// Reads `X-Ezllm-Budget`: "usd=3.20/monthly; tokens=812000/daily".
pub fn parse_left(header: &str) -> Left {
    let mut left = Left::default();
    for part in header.split(';') {
        let Some((name, rest)) = part.trim().split_once('=') else { continue };
        let amount = rest.split('/').next().unwrap_or_default().trim();
        match name.trim() {
            "usd" => left.usd = amount.parse().ok(),
            "tokens" => left.tokens = amount.parse().ok(),
            _ => {}
        }
    }
    left
}

/// One request as ezllm recorded it, which happens a moment after the reply ends.
pub fn on_record(cfg: &AiConfig, call_id: &str) -> Option<Value> {
    if known(cfg).is_none() || !call_id.starts_with("c_") || !call_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    for wait in [100, 200, 400, 800, 0] {
        match get(cfg, &format!("ezllm/calls/{call_id}"))? {
            (200, call) => return Some(call),
            (404, _) => std::thread::sleep(Duration::from_millis(wait)),
            _ => return None,
        }
    }
    None
}

/// What one request cost: USD (None when unpriced) and tokens.
pub fn call_cost(cfg: &AiConfig, call_id: &str) -> Option<(Option<f64>, u64)> {
    let call = on_record(cfg, call_id)?;
    let tokens = ["in", "out", "cache_read", "cache_write"].iter().map(|k| call["tokens"][k].as_u64().unwrap_or(0)).sum();
    Some((call["cost_usd"].as_f64(), tokens))
}

/// What the conversation has cost on ezllm so far.
pub fn spent(cfg: &AiConfig, session: &str) -> Option<Spent> {
    if known(cfg).is_none() || session.trim().is_empty() {
        return None;
    }
    let (status, s) = get(cfg, &format!("ezllm/sessions/{}", session.trim()))?;
    match status {
        200 => Some(Spent { calls: s["calls"].as_u64().unwrap_or(0), usd: s["cost_usd"].as_f64() }),
        404 => Some(Spent::default()),
        _ => None,
    }
}

/// Is there less left than three more steps like the last one? Then it's
/// time to wrap up before the key's cap stops the work halfway.
pub fn running_low(left: Left, last_usd: Option<f64>, last_tokens: u64) -> bool {
    // A hair of slack: $0.30 left after a $0.10 step is three more steps.
    let usd = matches!((left.usd, last_usd), (Some(l), Some(c)) if c > 0.0 && l < 3.0 * c - 1e-9);
    let tokens = matches!(left.tokens, Some(l) if last_tokens > 0 && l < 3 * last_tokens);
    usd || tokens
}

pub fn money(usd: f64) -> String {
    if usd < 0.01 { format!("${usd:.4}") } else { format!("${usd:.2}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn effort_is_the_one_set_or_the_nearest_the_model_takes() {
        let takes = s(&["none", "low", "high", "max"]);
        assert_eq!(pick_effort("high", &takes, false).as_deref(), Some("high"));
        assert_eq!(pick_effort("medium", &takes, false).as_deref(), Some("low"));
        assert_eq!(pick_effort("xhigh", &takes, false).as_deref(), Some("high"));
        // Below everything it takes: the lowest above.
        assert_eq!(pick_effort("minimal", &s(&["low", "high"]), false).as_deref(), Some("low"));
        // A model that needs reasoning is never told none.
        assert_eq!(pick_effort("none", &takes, true).as_deref(), Some("low"));
        assert_eq!(pick_effort("minimal", &takes, true).as_deref(), Some("low"));
        assert_eq!(pick_effort("unheard-of", &takes, false), None);
    }

    #[test]
    fn cards_read_what_ezllm_sends() {
        let cards = parse_cards(&json!({"data": [
            {"id": "acme/glm", "kind": "model", "context_size": 200000, "bridge": false,
             "reasoning": {"values": ["none", "low", "HIGH"], "required": false}},
            {"id": "coder", "kind": "combo", "context_size": null, "bridge": true, "reasoning": null},
            {"id": "sub/sonnet", "reasoning": {"values": null, "required": true}},
        ]}));
        assert_eq!(cards["acme/glm"], Card { context: Some(200_000), efforts: Some(s(&["none", "low", "high"])), effort_required: false, bridge: false });
        assert_eq!(cards["coder"], Card { context: None, efforts: None, effort_required: false, bridge: true });
        assert_eq!(cards["sub/sonnet"], Card { effort_required: true, ..Card::default() });
    }

    #[test]
    fn an_endpoint_that_doesnt_answer_is_asked_again() {
        let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", dead.local_addr().unwrap());
        drop(dead);
        lock(&ASKED_IN_TESTS).push(url.clone());
        let cfg = AiConfig { base_url: url, ..AiConfig::default() };
        assert!(found(&cfg).is_none());
        assert!(!lock(&FOUND).iter().any(|(k, _)| *k == key(&cfg)), "not kept as a plain endpoint");
    }

    #[test]
    fn budget_header_and_when_it_runs_low() {
        assert_eq!(parse_left("usd=3.20/monthly; tokens=812000/daily"), Left { usd: Some(3.2), tokens: Some(812_000) });
        assert_eq!(parse_left("usd=0.30/daily"), Left { usd: Some(0.3), tokens: None });
        assert_eq!(parse_left(""), Left::default());
        // $0.30 left, the last step cost $0.10: exactly three more is enough.
        assert!(!running_low(parse_left("usd=0.30/daily"), Some(0.10), 0));
        assert!(running_low(parse_left("usd=0.29/daily"), Some(0.10), 0));
        assert!(running_low(parse_left("tokens=29999/daily"), None, 10_000));
        // Nothing known about the last step: no reason to stop.
        assert!(!running_low(parse_left("usd=0.01/daily"), None, 0));
        assert!(!running_low(Left::default(), Some(5.0), 1_000_000));
    }
}
