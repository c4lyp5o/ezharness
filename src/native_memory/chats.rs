//! Conversations from another agent: `ezharness memory import-chats FILE`.
//!
//! One conversation per line:
//! `{"id": "…", "title": "…", "messages": [{"role": "user", "text": "…", "at": 1760000000}, …]}`,
//! with `at` in seconds since 1970. Each becomes the owner's conversation in
//! this workspace, dated as it was, its turns finished and queued to be learned
//! from like any other. A line imported before is skipped.
use super::*;
use std::io::BufRead;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Chat {
    id: String,
    #[serde(default)]
    title: String,
    messages: Vec<Said>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Said {
    role: String,
    text: String,
    at: u64,
}

const MOST_FILE: u64 = 1 << 30;
/// A message longer than that is cut.
const MOST_TEXT: usize = 100_000;

pub(super) fn import_chats(p: &Paths, file: &str) -> Result<String> {
    let f = fs::File::open(file).map_err(|e| format!("{file}: {e}"))?;
    if f.metadata().map_err(|e| e.to_string())?.len() > MOST_FILE {
        return Err(format!("{file} is bigger than 1 GB"));
    }
    let mut db = open(p)?;
    let root = workspace(p)?;
    let (mut added, mut messages, mut before, mut changed, mut empty) = (0, 0, 0, 0, 0);
    let latest = session::now() + 86_400;
    for (n, line) in io::BufReader::new(f).lines().enumerate() {
        let line = line.map_err(|e| format!("{file}: {e}"))?;
        if line.trim().is_empty() {
            continue;
        }
        let bad = |e: String| format!("{file}, line {}: {e}", n + 1);
        let chat: Chat = serde_json::from_str(&line).map_err(|e| bad(e.to_string()))?;
        if chat.id.trim().is_empty() || chat.id.len() > 200 {
            return Err(bad("its id must be 1 to 200 characters".into()));
        }
        for m in &chat.messages {
            if m.role != "user" && m.role != "assistant" {
                return Err(bad(format!("a message's role is {:?}, not user or assistant", m.role)));
            }
            if m.at == 0 || m.at > latest {
                return Err(bad(format!("a message's time {} isn't a time in seconds since 1970, up to now", m.at)));
            }
        }
        let said: Vec<&Said> = chat.messages.iter().filter(|m| !m.text.trim().is_empty()).collect();
        if !said.iter().any(|m| m.role == "user") {
            empty += 1;
            continue;
        }
        let key = format!("chat:{}", chat.id);
        let digest = Sha256::digest(line.as_bytes());
        let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
        let prior: Option<Vec<u8>> = sql(tx
            .query_row("SELECT digest FROM imports WHERE workspace=?1 AND alias=?2", params![root, key], |r| r.get(0))
            .optional())?;
        if let Some(prior) = prior {
            if prior == digest[..] { before += 1 } else { changed += 1 }
            continue;
        }
        let project = project(&tx, p)?;
        let (first, last) = (said[0].at, said.iter().map(|m| m.at).max().unwrap_or(said[0].at));
        let t = session::local(first);
        let hash = Sha256::digest(chat.id.as_bytes());
        let alias = format!("{:04}{:02}{:02}-{:02}{:02}{:02}-i{:02x}{:02x}{:02x}{:02x}", t.year, t.month, t.day, t.hour, t.min, t.sec, hash[0], hash[1], hash[2], hash[3]);
        let taken: bool = sql(tx.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE project=?1 AND alias=?2)", params![project, alias], |r| r.get(0)))?;
        if taken {
            return Err(bad(format!("another conversation is already called {alias}")));
        }
        let mut values = vec![];
        let mut turns: Vec<Vec<Event>> = vec![];
        for m in &said {
            if m.role == "user" || turns.is_empty() {
                turns.push(vec![]);
            }
            let text = match m.text.char_indices().nth(MOST_TEXT) {
                Some((end, _)) => format!("{}…", &m.text[..end]),
                None => m.text.clone(),
            };
            let value = serde_json::json!({ "role": m.role, "content": text });
            let mut event = Event::new(&m.role, value.clone());
            event.recorded = m.at;
            turns.last_mut().expect("one at least").push(event);
            values.push(value);
        }
        let title = chat.title.split_whitespace().collect::<Vec<_>>().join(" ");
        let meta = Meta { id: alias.clone(), audience: OWNER.into(), title: session::clip(&title, 120), created: first, updated: last, turns: turns.len(), ..Meta::default() };
        let header = serde_json::to_string(&meta).map_err(|e| e.to_string())?;
        sql(tx.execute("INSERT INTO sessions(project,alias,audience,updated,metadata,turn) VALUES(?1,?2,?3,?4,?5,?6)",
            params![project, alias, OWNER, last as i64, header, turns.len() as i64]))?;
        let id = tx.last_insert_rowid();
        for (i, mut events) in turns.into_iter().enumerate() {
            let turn = i as i64 + 1;
            let mut done = Event::new("completed", serde_json::json!({}));
            done.recorded = events.last().map_or(first, |e| e.recorded);
            events.push(done);
            append(&tx, id, turn, Some(project), &events)?;
            sql(tx.execute("INSERT INTO jobs(session,turn) VALUES(?1,?2) ON CONFLICT DO NOTHING", params![id, turn]))?;
        }
        update_projection(&tx, id, &values, Some(0))?;
        sql(tx.execute("INSERT INTO imports VALUES(?1,?2,?3)", params![root, key, &digest[..]]))?;
        sql(tx.commit())?;
        added += 1;
        messages += values.len();
    }
    if added > 0 {
        wake(p);
    }
    let mut out = format!("Imported {added} conversation(s), {messages} message(s).");
    if before > 0 {
        out += &format!(" {before} were imported before.");
    }
    if changed > 0 {
        out += &format!(" {changed} changed since they were imported, and were left as they were.");
    }
    if empty > 0 {
        out += &format!(" {empty} had nothing you said.");
    }
    if added > 0 {
        out += " ezharness learns from them in the background: `ezharness memory status` shows how far it got.";
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_memory::tests::Home;

    #[test]
    fn conversations_from_another_agent_keep_their_dates() {
        let home = Home::new();
        let p = home.workspace("repo");
        let file = p.root.join("chats.jsonl");
        // 2026-10-01 09:00 and 09:05 UTC; 2026-10-02.
        let line = r#"{"id": "h-1", "title": "Garden", "messages": [{"role": "user", "text": "I planted the heirloom tomatoes today.", "at": 1790845200}, {"role": "assistant", "text": "Lovely!", "at": 1790845210}, {"role": "assistant", "text": " ", "at": 1790845211}, {"role": "user", "text": "And the basil.", "at": 1790845500}, {"role": "assistant", "text": "Noted.", "at": 1790845510}]}"#;
        let only_ours = r#"{"id": "h-2", "messages": [{"role": "assistant", "text": "Good morning", "at": 1790931600}]}"#;
        std::fs::write(&file, format!("{line}\n\n{only_ours}\n")).unwrap();
        let path = file.to_string_lossy().to_string();
        let said = maintenance(&p, &["import-chats".into(), path.clone()], false).unwrap();
        assert!(said.starts_with("Imported 1 conversation(s), 4 message(s).") && said.contains("1 had nothing you said"), "{said}");

        let db = open(&p).unwrap();
        let mut stmt = db.prepare("SELECT turn,kind,recorded FROM events ORDER BY seq").unwrap();
        let rows: Vec<(i64, String, i64)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect();
        assert_eq!(rows, [(1, "user".into(), 1790845200), (1, "assistant".into(), 1790845210), (1, "completed".into(), 1790845210),
            (2, "user".into(), 1790845500), (2, "assistant".into(), 1790845510), (2, "completed".into(), 1790845510)]);
        let jobs: i64 = db.query_row("SELECT count(*) FROM jobs", [], |r| r.get(0)).unwrap();
        let (audience, title): (String, String) = db.query_row("SELECT audience,json_extract(metadata,'$.title') FROM sessions", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((jobs, audience.as_str(), title.as_str()), (2, OWNER, "Garden"));
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        let found = recall(&p, &ctl, "When did I plant the heirloom tomatoes?").unwrap();
        assert!(found.contains("heirloom tomatoes") && found.contains("2026-10-01"), "{found}");

        // Again: nothing new. Changed: left as it was.
        assert!(maintenance(&p, &["import-chats".into(), path.clone()], false).unwrap().starts_with("Imported 0 conversation(s), 0 message(s). 1 were imported before."));
        std::fs::write(&file, line.replace("Noted.", "Noted!")).unwrap();
        assert!(maintenance(&p, &["import-chats".into(), path.clone()], false).unwrap().contains("1 changed since"));
        for (bad, why) in [(r#"{"id": "x", "messages": [{"role": "system", "text": "a", "at": 1}]}"#, "line 1: a message's role"),
                           (r#"{"id": "x", "messages": [{"role": "user", "text": "a", "at": 99999999999}]}"#, "isn't a time"),
                           (r#"{"id": "x", "messages": [], "extra": 1}"#, "unknown field")] {
            std::fs::write(&file, bad).unwrap();
            let e = maintenance(&p, &["import-chats".into(), path.clone()], false).unwrap_err();
            assert!(e.contains(why), "{e}");
        }
    }
}
