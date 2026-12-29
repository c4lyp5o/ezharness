//! SSE streaming: merge provider deltas into one assistant message.
use crate::config::{AiConfig, AiProvider};
use crate::llm::Usage;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

fn silent_for(secs: u64) -> String {
    format!("the model sent nothing for {secs}s, so ezharness stopped waiting")
}

/// Merge one streamed `delta` into the message being built.
pub fn merge_delta(delta: &Value, content: &mut String, calls: &mut Vec<Value>, on_text: &mut dyn FnMut(&str), on_reasoning: &mut dyn FnMut(&str)) {
    if let Some(c) = delta["content"].as_str().filter(|c| !c.is_empty()) {
        content.push_str(c);
        on_text(c);
    }
    for key in ["reasoning_content", "reasoning"] {
        if let Some(r) = delta[key].as_str().filter(|r| !r.is_empty()) {
            on_reasoning(r);
            break;
        }
    }
    for tc in delta["tool_calls"].as_array().into_iter().flatten() {
        let idx = tc["index"].as_u64().map(|i| i as usize).unwrap_or_else(|| {
            // No index: a new call when it carries an id, else continue the last.
            if tc["id"].as_str().is_some_and(|s| !s.is_empty()) || calls.is_empty() { calls.len() } else { calls.len() - 1 }
        });
        while calls.len() <= idx {
            calls.push(json!({"id": "", "type": "function", "function": {"name": "", "arguments": ""}}));
        }
        let slot = &mut calls[idx];
        if let Some(id) = tc["id"].as_str().filter(|s| !s.is_empty()) {
            slot["id"] = json!(id);
        }
        if let Some(name) = tc["function"]["name"].as_str().filter(|s| !s.is_empty()) {
            let cur = slot["function"]["name"].as_str().unwrap_or("");
            // Most providers send the name once; a few stream it in pieces.
            let merged = if cur.is_empty() || cur == name { name.to_string() } else { format!("{cur}{name}") };
            slot["function"]["name"] = json!(merged);
        }
        match &tc["function"]["arguments"] {
            // In place: a big file comes in tens of thousands of pieces.
            Value::String(args) => match &mut slot["function"]["arguments"] {
                Value::String(cur) => cur.push_str(args),
                cur => *cur = json!(args),
            },
            Value::Object(_) => slot["function"]["arguments"] = json!(tc["function"]["arguments"].to_string()),
            _ => {}
        }
    }
}

/// Read a chat completion response (SSE stream or plain JSON) into an
/// assistant message. `Value::Null` means the stream carried nothing at all.
pub fn read_reply(resp: ureq::http::Response<ureq::Body>, cancel: &AtomicBool, snapshots: &mut Usage, cfg: &AiConfig, on_text: &mut dyn FnMut(&str), on_reasoning: &mut dyn FnMut(&str)) -> Result<Value, String> {
    let status = resp.status().as_u16();
    let streaming = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|ct| ct.contains("text/event-stream"));
    if !streaming {
        let mut body = resp.into_body();
        let read = crate::rt::unless_stopped(cancel, move || body.read_json::<Value>());
        let v = read.ok_or("cancelled")?.map_err(|e| format!("bad response (HTTP {status}): {e}"))?;
        snapshots.observe(crate::llm::usage_snapshot(&v));
        if let Some(m) = v["error"]["message"].as_str() {
            return Err(format!("HTTP {status}: {m}"));
        }
        let mut msg = super::reply_message(&v, cfg.provider);
        if !msg.is_object() {
            return Ok(Value::Null);
        }
        if let Some(c) = msg["content"].as_str() {
            on_text(c);
        }
        for key in ["reasoning_content", "reasoning"] {
            if let Some(r) = msg[key].as_str() {
                on_reasoning(r);
            }
        }
        if let Some(why) = v["choices"][0]["finish_reason"].as_str() {
            msg["finish_reason"] = json!(why);
        }
        return Ok(msg);
    }
    let (mut content, mut calls, mut saw_event, mut finished) = (String::new(), Vec::new(), false, false);
    let mut finish_reason: Option<String> = None;
    let mut anthropic = (cfg.provider == AiProvider::Anthropic).then(super::anthropic::Stream::default);
    // Always after the same time? Then something on the way, like a proxy, has a limit.
    let began = std::time::Instant::now();
    // Read elsewhere, so that a model that takes its time can't hold up a stop.
    let body = resp.into_body();
    let (tx, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(body.into_reader()).lines() {
            let failed = line.is_err();
            if tx.send(line).is_err() || failed {
                break;
            }
        }
    });
    loop {
        let line = match lines.recv_timeout(Duration::from_millis(50)) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) if !cancel.load(Ordering::Relaxed) => continue,
            Err(RecvTimeoutError::Timeout) => return Err("cancelled".into()),
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let line = line.map_err(|e| {
            let timed_out = e.kind() == std::io::ErrorKind::TimedOut || e.to_string().to_lowercase().contains("timeout");
            if timed_out { silent_for(cfg.timeout_secs) } else { format!("stream broke off after {}s: {e}", began.elapsed().as_secs()) }
        })?;
        let Some(data) = line.strip_prefix("data:").map(str::trim) else { continue };
        if data == "[DONE]" && anthropic.is_none() {
            finished = true;
            break;
        }
        if data.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else { continue };
        snapshots.observe(crate::llm::usage_snapshot(&v));
        if let Some(m) = v["error"]["message"].as_str().or(v["error"].as_str()) {
            return Err(format!("stream error: {m}"));
        }
        if let Some(stream) = &mut anthropic {
            if v["type"] == "message_stop" {
                finished = true;
                break;
            }
            stream.event(&v, snapshots, on_text, on_reasoning);
            continue;
        }
        saw_event = true;
        if let Some(why) = v["choices"][0]["finish_reason"].as_str() {
            finished = true;
            finish_reason = Some(why.to_string());
        }
        merge_delta(&v["choices"][0]["delta"], &mut content, &mut calls, on_text, on_reasoning);
    }
    if let Some(stream) = anthropic {
        return if finished { Ok(stream.finish()) } else { Err("model stream ended before message_stop".into()) };
    }
    if !saw_event && content.is_empty() && calls.is_empty() {
        return Ok(Value::Null);
    }
    // Half a call can't run. Text without an end is taken: some servers never say that it's over.
    let half = |c: &Value| c["function"]["arguments"].as_str().is_some_and(|a| !a.trim().is_empty() && serde_json::from_str::<Value>(a).is_err());
    if !finished && (content.is_empty() && calls.is_empty() || calls.iter().any(half)) {
        return Err("model stream ended before the reply was complete".into());
    }
    let mut msg = json!({"role": "assistant", "content": content});
    if !calls.is_empty() {
        msg["tool_calls"] = Value::Array(calls);
    }
    if let Some(why) = finish_reason {
        msg["finish_reason"] = json!(why);
    }
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_tool_calls_and_reasoning() {
        let (mut content, mut calls) = (String::new(), Vec::new());
        let mut text = String::new();
        let mut thought = String::new();
        let mut on_t = |s: &str| text.push_str(s);
        let mut on_r = |s: &str| thought.push_str(s);
        merge_delta(&json!({"content": "hi", "reasoning_content": "hmm", "tool_calls": [{"index": 0, "id": "c1", "function": {"name": "read", "arguments": "{\"path\""}}]}), &mut content, &mut calls, &mut on_t, &mut on_r);
        merge_delta(&json!({"tool_calls": [{"index": 0, "function": {"arguments": ":\"x\"}"}}]}), &mut content, &mut calls, &mut on_t, &mut on_r);
        merge_delta(&json!({"tool_calls": [{"index": 1, "id": "c2", "function": {"name": "grep", "arguments": {"pattern": "a"}}}]}), &mut content, &mut calls, &mut on_t, &mut on_r);
        assert_eq!(content, "hi");
        assert_eq!(text, "hi");
        assert_eq!(thought, "hmm");
        assert_eq!(calls[0]["function"]["arguments"], "{\"path\":\"x\"}");
        assert_eq!(calls[1]["function"]["name"], "grep");
        assert_eq!(serde_json::from_str::<Value>(calls[1]["function"]["arguments"].as_str().unwrap()).unwrap()["pattern"], "a");
    }
}
