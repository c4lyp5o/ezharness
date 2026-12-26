//! Keeping the conversation inside the context window: estimate size, trim
//! old tool output, and compact older turns into a summary.
use crate::config::AiConfig;
use crate::llm::Usage;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::Read as _;
use std::sync::atomic::{AtomicBool, Ordering};

/// Rough token estimate (≈3.5 bytes per token) plus room for tool specs.
pub fn estimate_tokens(msgs: &[Value]) -> usize {
    msgs.iter().map(|m| m.to_string().len()).sum::<usize>() * 2 / 7 + 5_000
}

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    s[..crate::session::floor_char(s, max)].to_string()
}

fn ends(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let room = max - "…".len();
    let head = s.floor_char_boundary(room / 2);
    let tail = s.ceil_char_boundary(s.len() - (room - head));
    format!("{}…{}", &s[..head], &s[tail..])
}

fn artifact_note(content: &str) -> &str {
    content.lines().rev().find(|line| {
        line.contains("More at ") && line.contains("/scratch/results/")
    }).unwrap_or("")
}

fn stub(content: &str) -> String {
    if content.starts_with("$ ") {
        // Shell output: keep the command line and the tail (status, errors).
        let lines: Vec<&str> = content.lines().collect();
        let head = clip(lines.first().copied().unwrap_or(""), 300);
        let tail: Vec<String> = lines.iter().skip(1).rev().take(8).rev().map(|l| clip(l, 200)).collect();
        return format!("{head}\n…[older command output trimmed to save context]\n{}", tail.join("\n"));
    }
    let note = artifact_note(content);
    format!("{}\n…[older tool output trimmed to save context; call the tool again if you need it]\n{}", clip(content, 600), clip(note, 400))
}

/// Replace old results and completed write payloads with stubs until the
/// estimate is under `target` tokens. The newest `keep_last` messages stay intact.
pub fn trim_history(msgs: &mut [Value], target: usize, keep_last: usize) -> bool {
    let mut changed = false;
    let cutoff = msgs.len().saturating_sub(keep_last);
    let completed_writes: HashSet<String> = msgs[..cutoff].iter().filter_map(|m| {
        if m["role"] != "tool" { return None; }
        let text = m["content"].as_str()?;
        ["Wrote ", "Created ", "Edited "].iter().any(|prefix| text.starts_with(prefix))
            .then(|| m["tool_call_id"].as_str().map(str::to_string)).flatten()
    }).collect();
    // As `estimate_tokens` counts, without going through all of it for each message.
    let mut length: usize = msgs.iter().map(|m| m.to_string().len()).sum();
    for msg in &mut msgs[..cutoff] {
        if length * 2 / 7 + 5_000 <= target {
            break;
        }
        let was = msg.to_string().len();
        if msg["role"] == "tool" {
            let c = msg["content"].as_str().unwrap_or("");
            if c.len() > 2_000 && !c.contains("[older tool output trimmed") && !c.contains("[older command output trimmed") {
                let s = stub(c);
                msg["content"] = json!(s);
                changed = true;
            }
        } else if msg["role"] == "user" {
            // What was recalled for an older message has had its use.
            changed |= msg.as_object_mut().and_then(|m| m.remove("context")).is_some();
        } else if let Some(calls) = msg["tool_calls"].as_array_mut() {
            for call in calls {
                if !matches!(call["function"]["name"].as_str(), Some("write_file" | "edit_file"))
                    || !call["id"].as_str().is_some_and(|id| completed_writes.contains(id)) {
                    continue;
                }
                let Some(raw) = call["function"]["arguments"].as_str().filter(|s| s.len() > 2_000) else { continue };
                let Ok(mut args) = serde_json::from_str::<Value>(raw) else { continue };
                let Some(fields) = args.as_object_mut() else { continue };
                let mut trimmed = false;
                for name in ["content", "old_string", "new_string"] {
                    if let Some(value) = fields.get_mut(name).filter(|v| v.as_str().is_some_and(|s| s.len() > 600)) {
                        *value = json!(WRITE_OMITTED);
                        trimmed = true;
                    }
                }
                if trimmed {
                    call["function"]["arguments"] = json!(args.to_string());
                    changed = true;
                }
            }
        }
        length = length + msg.to_string().len() - was;
    }
    changed
}

const WRITE_OMITTED: &str = "[Older completed write payload omitted. Read the current file for its contents.]";

/// What trimming leaves in the history in place of text. A model may copy one
/// back as if it were the text: on 2026-12-16 one became a whole skill.
const PLACEHOLDERS: [&str; 3] = [WRITE_OMITTED, "[older tool output trimmed to save context", "[older command output trimmed to save context]"];

/// A placeholder that `new` brings in and `old` didn't have, with the error to give.
pub fn placeholder_in(new: &str, old: &str) -> Option<String> {
    PLACEHOLDERS.iter().find(|m| new.contains(*m) && !old.contains(*m)).map(|m| {
        format!("refused: the text contains `{m}`, which ezharness put in the history in place of text it dropped to save room. It isn't the real content. Read the file (or view the skill) again, and write what it should hold.")
    })
}

/// Indices of user messages (each starts a turn or carries an interjection).
pub fn turn_starts(msgs: &[Value]) -> Vec<usize> {
    msgs.iter().enumerate().filter(|(_, m)| m["role"] == "user").map(|(i, _)| i).collect()
}

/// Text rendering of a slice of the conversation for the summarizer.
pub fn render_transcript(slice: &[Value], max_chars: usize) -> String {
    let mut s = String::new();
    for m in slice {
        let role = m["role"].as_str().unwrap_or("");
        let content = match &m["content"] {
            Value::String(c) => c.clone(),
            Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
            _ => String::new(),
        };
        match role {
            "user" => s.push_str(&format!("\n[user]\n{}\n", ends(&content, 6_000))),
            "assistant" => {
                if !content.trim().is_empty() {
                    s.push_str(&format!("\n[assistant]\n{}\n", clip(&content, 6_000)));
                }
                for c in m["tool_calls"].as_array().into_iter().flatten() {
                    s.push_str(&format!("[tool call] {} {}\n", c["function"]["name"].as_str().unwrap_or(""), clip(c["function"]["arguments"].as_str().unwrap_or(""), 400)));
                }
            }
            "tool" => {
                s.push_str(&format!("[tool result] {}\n", clip(&content, 1_500)));
                if content.len() > 1_500 {
                    let note = artifact_note(&content);
                    if !note.is_empty() { s.push_str(&format!("{}\n", clip(note, 400))); }
                }
            }
            _ => {}
        }
    }
    if s.len() > max_chars {
        // Keep the beginning (the goal) and the end (the current state).
        let head = clip(&s, max_chars / 3);
        let mut tail_start = s.len() - (max_chars - head.len());
        while !s.is_char_boundary(tail_start) {
            tail_start += 1;
        }
        return format!("{head}\n…[middle of the transcript omitted]…\n{}", &s[tail_start..]);
    }
    s
}

const SUMMARY_PROMPT: &str = "You compress the transcript of a coding agent's session so the agent can continue with far less context. Write a dense Markdown summary with these sections:\n\
## Goal\nKeep the original objective, constraints and latest user corrections.\n\
## Done so far\nKey actions, decisions and their reasons, files created or changed (paths), commands that worked.\n\
## Current state\nDistinguish attempted actions from confirmed results. Include completed checks, unresolved blockers and exact errors briefly.\n\
## Next steps\nWhat remains, in order.\n\
## Details to keep\nExact names, workspace and scratch artifact paths, source URLs, identifiers, versions and anything costly to rediscover.\n\
Be specific and complete but compact (at most about 900 words). Output only the summary.";

/// Summarize `slice` (plus an earlier summary) with one non-streaming request.
#[allow(clippy::too_many_arguments)]
pub fn summarize(http: &ureq::Agent, url: &str, cfg: &AiConfig, previous: &str, slice: &[Value], max_chars: usize, focus: Option<&str>, used: &mut Usage, cancel: &AtomicBool, before_send: impl FnOnce(&Value) -> Result<(), String>) -> Result<String, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let mut system = SUMMARY_PROMPT.to_string();
    if let Some(f) = focus.filter(|f| !f.trim().is_empty()) {
        system.push_str(&format!("\nThe user asked to focus especially on: {f}"));
    }
    let mut user = String::new();
    if !previous.trim().is_empty() {
        user.push_str(&format!("<previous_summary>\n{}\n</previous_summary>\n\n", previous.trim()));
    }
    user.push_str(&format!("<transcript>\n{}\n</transcript>", render_transcript(slice, max_chars)));
    let mut body = json!({"model": cfg.model, "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}], "stream": false});
    if let Some(n) = cfg.max_output_tokens {
        body["max_tokens"] = json!(n.max(4_000));
    }
    if cfg.turn_budget_tokens.is_some() && body.get("max_tokens").is_none() {
        body["max_tokens"] = json!(4_096);
    }
    if super::rejected(cfg, "max_tokens") && let Some(n) = body.as_object_mut().and_then(|b| b.remove("max_tokens")) {
        body["max_completion_tokens"] = n;
    }
    let body = super::request_body(body, cfg.provider);
    before_send(&body)?;
    let req = super::model_headers(http.post(url).header("content-type", "application/json"), cfg);
    used.attempts += 1;
    let got = crate::rt::unless_stopped(cancel, move || {
        let mut resp = req.send_json(body).map_err(|e| format!("summary request failed: {e}"))?;
        let mut raw = String::new();
        let _ = resp.body_mut().as_reader().read_to_string(&mut raw);
        Ok::<_, String>((resp.status().as_u16(), raw))
    });
    let (status, raw) = got.ok_or("cancelled")??;
    let parsed = serde_json::from_str::<Value>(&raw);
    if let Ok(v) = &parsed { used.accumulate(crate::llm::usage_snapshot(v)); }
    if !(200..300).contains(&status) {
        return Err(format!("summary failed (HTTP {status})"));
    }
    let v: Value = parsed.map_err(|e| format!("bad summary reply: {e}"))?;
    let reply = super::reply_message(&v, cfg.provider)["content"].as_str().unwrap_or("").trim().to_string();
    if reply.is_empty() {
        return Err("empty summary".into());
    }
    Ok(reply)
}

/// Only tool names and file paths are safe to carry over from calls. A result
/// message by itself does not prove success (it can even be an interruption).
pub fn local_summary(previous: &str, slice: &[Value]) -> String {
    const LIMIT: usize = 12_000;
    const ACTIONS: &str = "\nRecent tool attempts:\n";
    let (before, old) = previous.rsplit_once(ACTIONS).unwrap_or((previous, ""));
    let mut actions = std::collections::VecDeque::new();
    let mut remember = |line: String| {
        if actions.len() == 8 {
            actions.pop_front();
        }
        actions.push_back(line);
    };
    for line in old.lines().filter(|line| line.starts_with("Attempted ")) {
        remember(clip(line, 400));
    }
    const LATEST: &str = "\nLatest user direction: ";
    let (before, latest) = before.rsplit_once(LATEST).unwrap_or((before, ""));
    let mut history = ends(before, LIMIT);
    let mut latest = ends(latest, 2000);
    for m in slice {
        let text = m["content"].as_str().unwrap_or("").trim();
        match m["role"].as_str() {
            Some("user") => {
                let request = text.split("<system-reminder>").next().unwrap_or("").trim();
                if !request.is_empty() && !super::acknowledgement(request) {
                    let line = ends(request, 2000).replace('\n', " ");
                    if history.is_empty() {
                        history.push_str(&format!("User: {line}"));
                    } else {
                        latest = line;
                    }
                }
            }
            Some("assistant") => {
                if !text.is_empty() {
                    history.push_str(&format!("\nAssistant: {}", clip(text, 400).replace('\n', " ")));
                }
                for call in m["tool_calls"].as_array().into_iter().flatten() {
                    let f = &call["function"];
                    let Some(name) = f["name"].as_str() else { continue };
                    let mut line = format!("Attempted {}", clip(name, 80));
                    if matches!(name, "read_file" | "write_file" | "edit_file" | "list_dir" | "glob" | "grep" | "outline")
                        && let Some(args) = f["arguments"].as_str().and_then(|s| serde_json::from_str::<Value>(s).ok())
                        && let Some(path) = args["path"].as_str()
                    {
                        line.push(' ');
                        line.push_str(&ends(path, 300));
                    }
                    remember(line.replace(['\r', '\n'], " "));
                }
            }
            _ => {}
        }
    }
    let mut progress = if latest.is_empty() { String::new() } else { format!("{LATEST}{latest}") };
    if !actions.is_empty() {
        progress.push_str(ACTIONS);
        progress.push_str(&actions.into_iter().collect::<Vec<_>>().join("\n"));
    }
    format!("{}{}", ends(&history, LIMIT - progress.len()), progress)
}

/// Arguments that aren't a JSON object become `{}`: some servers refuse every
/// request with such a call in its history.
pub fn valid_arguments(msg: &mut Value) {
    for c in msg.get_mut("tool_calls").and_then(Value::as_array_mut).into_iter().flatten() {
        let ok = c["function"]["arguments"].as_str().and_then(|a| serde_json::from_str::<Value>(a).ok()).is_some_and(|v| v.is_object());
        if !ok {
            c["function"]["arguments"] = json!("{}");
        }
    }
}

/// Make the history valid after an interruption: every assistant tool call
/// gets a tool result, invalid argument JSON is replaced by `{}`.
pub fn sanitize(msgs: &mut Vec<Value>) {
    msgs.iter_mut().for_each(valid_arguments);
    let mut i = 0;
    while i < msgs.len() {
        let is_calls = msgs[i]["role"] == "assistant" && msgs[i]["tool_calls"].as_array().is_some_and(|a| !a.is_empty());
        if !is_calls {
            i += 1;
            continue;
        }
        let ids: Vec<String> = msgs[i]["tool_calls"].as_array().into_iter().flatten().filter_map(|c| c["id"].as_str().map(String::from)).collect();
        let mut j = i + 1;
        let mut have = HashSet::new();
        while j < msgs.len() && msgs[j]["role"] == "tool" {
            have.insert(msgs[j]["tool_call_id"].as_str().unwrap_or("").to_string());
            j += 1;
        }
        let missing: Vec<Value> = ids.iter().filter(|id| !have.contains(*id)).map(|id| json!({"role": "tool", "tool_call_id": id, "content": "(not run: the turn was interrupted)"})).collect();
        let n = missing.len();
        for (k, m) in missing.into_iter().enumerate() {
            msgs.insert(j + k, m);
        }
        i = j + n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_fills_missing_results() {
        let mut m = vec![
            json!({"role": "user", "content": "go"}),
            json!({"role": "assistant", "content": null, "tool_calls": [{"id": "a", "type": "function", "function": {"name": "x", "arguments": "{bad"}}, {"id": "b", "type": "function", "function": {"name": "y", "arguments": "{}"}}]}),
            json!({"role": "tool", "tool_call_id": "a", "content": "ok"}),
        ];
        sanitize(&mut m);
        assert_eq!(m.len(), 4);
        assert_eq!(m[3]["tool_call_id"], "b");
        assert_eq!(m[1]["tool_calls"][0]["function"]["arguments"], "{}");
    }

    #[test]
    fn trimming_stubs_old_tool_output() {
        let big = "x".repeat(50_000);
        let mut m = vec![json!({"role": "user", "content": "go"}), json!({"role": "tool", "tool_call_id": "a", "content": big}), json!({"role": "tool", "tool_call_id": "b", "content": format!("$ cargo test\n{}\nerror: boom\n[exit 1]", "y".repeat(50_000))}), json!({"role": "user", "content": "next"})];
        let before = estimate_tokens(&m);
        assert!(trim_history(&mut m, 1, 1));
        assert!(estimate_tokens(&m) < before / 4);
        let shell = m[2]["content"].as_str().unwrap();
        assert!(shell.starts_with("$ cargo test") && shell.contains("error: boom"));
    }

    #[test]
    fn trimming_drops_what_was_recalled_for_older_messages() {
        let recalled = json!(["Historical memory evidence: …"]);
        let mut m = vec![json!({"role": "user", "content": "go", "context": recalled}), json!({"role": "user", "content": "next", "context": recalled})];
        assert!(trim_history(&mut m, 1, 1));
        assert!(m[0].get("context").is_none() && m[1]["context"] == recalled, "{m:?}");
    }

    #[test]
    fn trimming_keeps_artifact_and_completed_write_path() {
        let args = json!({"path": "report.md", "content": "x".repeat(8000)});
        let note = "…[More at /home/you/.ezharness/projects/-w/scratch/results/session/page.txt. Use grep]";
        let mut messages = vec![
            json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"write_file","arguments":args.to_string()}}]}),
            json!({"role":"tool","tool_call_id":"a","content":"Created report.md (1 line)"}),
            json!({"role":"tool","tool_call_id":"b","content":format!("{}\n{note}", "y".repeat(5000))}),
            json!({"role":"user","content":"next"}),
        ];
        assert!(trim_history(&mut messages, 1, 1));
        let history = messages[0]["tool_calls"][0]["function"]["arguments"].as_str().unwrap();
        assert!(history.contains("report.md") && history.contains("payload omitted"));
        assert!(messages[2]["content"].as_str().unwrap().ends_with(note));
    }

    #[test]
    fn transcript_keeps_head_and_tail() {
        let msgs: Vec<Value> = (0..200).map(|i| json!({"role": "user", "content": format!("message number {i}")})).collect();
        let t = render_transcript(&msgs, 2_000);
        assert!(t.contains("message number 0") && t.contains("message number 199") && t.contains("omitted"));
    }
}
