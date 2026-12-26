//! Translate at the HTTP boundary so saved conversations can use either API.
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

// Thinking comes out of the same allowance as the reply, and current models always think.
pub(super) const STREAM_MAX_TOKENS: usize = 64_000;
// Small enough for a request without streaming to finish in time, and for a turn budget's estimate.
pub(super) const MAX_TOKENS: usize = 16_000;
pub(super) const CONTENT_LAYOUT: &str = "anthropic_content_layout";

/// The reply allowance for a chat turn: what the user set, or room to think and write a file.
pub(super) fn max_tokens(cfg: &crate::config::AiConfig) -> usize {
    let default = if cfg.turn_budget_tokens.is_some() { MAX_TOKENS } else { STREAM_MAX_TOKENS };
    cfg.max_output_tokens.unwrap_or(default)
}

/// Anthropic's levels start at `low`, so the lowest of ours maps there.
pub(super) fn effort(level: &str) -> &str {
    if level == "minimal" { "low" } else { level }
}

pub(super) fn request(body: Value) -> Value {
    let mut system = Vec::new();
    let mut messages: Vec<Value> = Vec::new();
    for message in body["messages"].as_array().into_iter().flatten() {
        let role = match message["role"].as_str() {
            Some("system") => {
                system.extend(message["content"].as_str().filter(|s| !s.is_empty()));
                continue;
            }
            Some("tool" | "user") => "user",
            Some("assistant") => "assistant",
            _ => continue,
        };
        let mut blocks = content_blocks(&message["content"]);
        if message["role"] == "tool" && message["tool_call_id"].is_string() {
            blocks = vec![json!({
                "type": "tool_result", "tool_use_id": message["tool_call_id"], "content": blocks,
            })];
        }
        if role == "assistant" {
            let calls = message["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .map(tool_use);
            if let Some(layout) = message[CONTENT_LAYOUT].as_array() {
                let calls: Vec<_> = calls.collect();
                blocks = layout
                    .iter()
                    .filter_map(|block| {
                        if let Some(index) = block.as_u64() {
                            calls.get(index as usize).cloned()
                        } else {
                            Some(block.clone())
                        }
                    })
                    .collect();
            } else {
                blocks.extend(calls);
            }
        }
        if blocks.is_empty() {
            continue;
        }
        if let Some(last) = messages.last_mut().filter(|m| m["role"] == role) {
            last["content"]
                .as_array_mut()
                .expect("content blocks")
                .extend(blocks);
        } else {
            messages.push(json!({"role": role, "content": blocks}));
        }
    }

    let mut out = json!({
        "model": body["model"], "stream": body["stream"], "messages": messages,
        "max_tokens": body["max_tokens"].as_u64().unwrap_or(if body["stream"] == true { STREAM_MAX_TOKENS } else { MAX_TOKENS } as u64),
    });
    for passed in ["cache_control", "output_config"] {
        if body[passed].is_object() {
            out[passed] = body[passed].clone();
        }
    }
    if !system.is_empty() {
        out["system"] = json!(system.join("\n\n"));
        // The top-level mark moves with the end of the conversation. This one
        // stays after the tools and the system prompt, which a new session in
        // the same folder shares, so it reads them from the cache.
        if body["cache_control"].is_object() {
            out["system"] = json!([{"type": "text", "text": out["system"], "cache_control": {"type": "ephemeral"}}]);
        }
    }
    if let Some(tools) = body["tools"].as_array().filter(|tools| !tools.is_empty()) {
        out["tools"] = Value::Array(tools.iter().map(|t| {
            let f = &t["function"];
            json!({"name": f["name"], "description": f["description"], "input_schema": f["parameters"]})
        }).collect());
    }
    out
}

fn tool_use(call: &Value) -> Value {
    let input = call["function"]["arguments"]
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    json!({"type": "tool_use", "id": call["id"], "name": call["function"]["name"], "input": input})
}

pub(super) fn strip_layout(messages: &mut [Value]) {
    for message in messages.iter_mut().filter_map(Value::as_object_mut) {
        message.remove(CONTENT_LAYOUT);
    }
}

fn content_blocks(content: &Value) -> Vec<Value> {
    if let Some(text) = content.as_str().filter(|s| !s.trim().is_empty()) {
        return vec![json!({"type": "text", "text": text})];
    }
    content.as_array().into_iter().flatten().filter_map(|part| {
        match part["type"].as_str()? {
            "text" if part["text"].as_str().is_some_and(|s| !s.trim().is_empty()) => Some(part.clone()),
            "image_url" => {
                let data_url = part["image_url"]["url"].as_str()?.strip_prefix("data:")?;
                let (media_type, data) = data_url.split_once(";base64,")?;
                Some(json!({"type": "image", "source": {"type": "base64", "media_type": media_type, "data": data}}))
            }
            _ => None,
        }
    }).collect()
}

pub(super) fn message(reply: &Value) -> Value {
    let Some(blocks) = reply["content"].as_array() else {
        return Value::Null;
    };
    let mut text = String::new();
    let mut thinking = String::new();
    let mut calls = Vec::new();
    let mut layout = Vec::new();
    let mut signed = false;
    for block in blocks {
        match block["type"].as_str() {
            Some("text") => {
                text.push_str(block["text"].as_str().unwrap_or_default());
                layout.push(block.clone());
            }
            Some("thinking" | "redacted_thinking") => {
                thinking.push_str(block["thinking"].as_str().unwrap_or_default());
                if block["signature"].is_string() || block["type"] == "redacted_thinking" {
                    signed = true;
                    layout.push(block.clone());
                }
            }
            Some("tool_use") if block["name"].as_str().is_some_and(|name| !name.is_empty()) => {
                // Keep the order of signed blocks without duplicating tool arguments in the session.
                layout.push(json!(calls.len()));
                let args = block["partial_json"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| block["input"].to_string());
                calls.push(json!({
                    "type": "function", "id": block["id"],
                    "function": {"name": block["name"], "arguments": args},
                }));
            }
            _ => {}
        }
    }
    let mut message = json!({"role": "assistant", "content": text});
    if !thinking.is_empty() {
        message["reasoning_content"] = json!(thinking);
    }
    if !calls.is_empty() {
        message["tool_calls"] = json!(calls);
        if signed {
            message[CONTENT_LAYOUT] = json!(layout);
        }
    }
    message
}

#[derive(Default)]
pub(super) struct Stream {
    blocks: BTreeMap<u64, Value>,
    usage: Map<String, Value>,
    stop: Option<String>,
}

impl Stream {
    pub(super) fn event(
        &mut self,
        event: &Value,
        snapshots: &mut super::Usage,
        on_text: &mut dyn FnMut(&str),
        on_thinking: &mut dyn FnMut(&str),
    ) {
        match event["type"].as_str() {
            Some("message_start") => self.observe(&event["message"]["usage"], snapshots),
            Some("message_delta") => {
                self.stop = event["delta"]["stop_reason"].as_str().map(str::to_owned).or(self.stop.take());
                self.observe(&event["usage"], snapshots);
            }
            Some("content_block_start") => {
                let Some(index) = event["index"].as_u64() else {
                    return;
                };
                let block = &event["content_block"];
                if let Some(text) = block["text"].as_str().filter(|s| !s.is_empty()) {
                    on_text(text);
                }
                if let Some(thought) = block["thinking"].as_str().filter(|s| !s.is_empty()) {
                    on_thinking(thought);
                }
                if block.is_object() {
                    self.blocks.insert(index, block.clone());
                }
            }
            Some("content_block_delta") => {
                let Some(block) = event["index"]
                    .as_u64()
                    .and_then(|i| self.blocks.get_mut(&i))
                else {
                    return;
                };
                let delta = &event["delta"];
                let field = match delta["type"].as_str() {
                    Some("text_delta") => "text",
                    Some("thinking_delta") => "thinking",
                    Some("signature_delta") => "signature",
                    Some("input_json_delta") => "partial_json",
                    _ => return,
                };
                let Some(chunk) = delta[field].as_str() else {
                    return;
                };
                match field {
                    "text" => on_text(chunk),
                    "thinking" => on_thinking(chunk),
                    _ => {}
                }
                let value = &mut block[field];
                match value {
                    Value::String(text) => text.push_str(chunk),
                    _ => *value = json!(chunk),
                }
            }
            _ => {}
        }
    }

    fn observe(&mut self, usage: &Value, snapshots: &mut super::Usage) {
        if let Some(fields) = usage.as_object() {
            self.usage.extend(fields.clone());
        }
        snapshots.observe(super::usage_snapshot(&json!({"usage": self.usage})));
    }

    pub(super) fn finish(self) -> Value {
        let mut out = message(&json!({"content": self.blocks.into_values().collect::<Vec<_>>()}));
        if let Some(why) = self.stop {
            out["finish_reason"] = json!(why);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AiConfig;

    #[test]
    fn replies_have_room_to_think_unless_a_budget_or_cap_says_less() {
        let mut cfg = AiConfig::default();
        assert_eq!(max_tokens(&cfg), 64_000);
        cfg.turn_budget_tokens = Some(150_000);
        assert_eq!(max_tokens(&cfg), 16_000);
        cfg.max_output_tokens = Some(2_000);
        assert_eq!(max_tokens(&cfg), 2_000);
        let one_shot = request(json!({"model": "m", "stream": false, "messages": []}));
        assert_eq!(one_shot["max_tokens"], 16_000);
        let chat = request(json!({"model": "m", "stream": true, "messages": []}));
        assert_eq!(chat["max_tokens"], 64_000);
    }

    #[test]
    fn caching_is_asked_for_only_when_set() {
        let plain = request(json!({"model": "m", "messages": []}));
        assert!(plain.get("cache_control").is_none());
        let cached = request(json!({"model": "m", "messages": [], "cache_control": {"type": "ephemeral"}}));
        assert_eq!(cached["cache_control"], json!({"type": "ephemeral"}));
    }

    #[test]
    fn the_system_prompt_and_tools_keep_a_mark_of_their_own() {
        let messages = json!([{"role": "system", "content": "Be useful."}, {"role": "user", "content": "hi"}]);
        let plain = request(json!({"model": "m", "messages": messages}));
        assert_eq!(plain["system"], "Be useful.");
        let cached = request(json!({"model": "m", "messages": messages, "cache_control": {"type": "ephemeral"}}));
        assert_eq!(cached["system"], json!([{"type": "text", "text": "Be useful.", "cache_control": {"type": "ephemeral"}}]));
        assert_eq!(cached["cache_control"], json!({"type": "ephemeral"}), "and the one that moves");
    }

    #[test]
    fn effort_goes_in_output_config_from_low_up() {
        assert_eq!([effort("minimal"), effort("low"), effort("xhigh")], ["low", "low", "xhigh"]);
        let sent = request(json!({"model": "m", "messages": [], "output_config": {"effort": "high"}}));
        assert_eq!(sent["output_config"], json!({"effort": "high"}));
    }
}
