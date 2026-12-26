//! What memory plugins get from the archive (see `providers.rs`): the owner's
//! finished turns, what was forgotten since, and whether a message they cite
//! may come up where they're asked.
use super::{open, sql, Paths, Result};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use crate::os::OpenOptionsExt;
use std::path::PathBuf;

/// What the user said, and what the agent answered. Not tool output, notes or
/// what recall added.
const SAID: &str = "'user','legacy-user','correction'";
const ANSWERED: &str = "'assistant','legacy-assistant'";
/// Has words. A correction's are only in what was saved: it isn't searched.
const WORDS: &str = "(e.searchable!='' OR e.kind='correction')";

/// A turn is over when it says so, when another follows it, or when nothing
/// has happened in it for this long (it was cut off).
const SETTLED_AFTER: u64 = 1800;

pub struct Message {
    pub id: i64,
    pub reference: String,
    /// `user` or `assistant`.
    pub role: &'static str,
    pub text: String,
    pub recorded: u64,
}

pub struct Turn {
    /// `session:turn`.
    pub id: String,
    pub project: Option<String>,
    pub messages: Vec<Message>,
}

/// The owner's messages after `cursor` that memory plugins haven't had, a
/// turn at a time, oldest first, up to `most` turns. For each turn: what the
/// user said, and the agent's last answer. Also the new cursor: everything up
/// to it was given, or will never be.
pub fn unsent(p: &Paths, cursor: i64, sent: &HashSet<i64>, most: usize) -> Result<(Vec<Turn>, i64)> {
    let db = open(p)?;
    let looked = most * 4 + 64;
    let since = crate::session::now().saturating_sub(SETTLED_AFTER) as i64;
    let mut stmt = sql(db.prepare(&format!(
        "SELECT e.session,e.turn,min(e.id),max(e.id),
           EXISTS(SELECT 1 FROM events m WHERE m.session=e.session AND m.turn=e.turn AND m.kind IN ('completed','interrupted'))
           OR EXISTS(SELECT 1 FROM events l WHERE l.session=e.session AND l.turn>e.turn)
           OR (SELECT max(r.recorded) FROM events r WHERE r.session=e.session AND r.turn=e.turn)<?2
         FROM events e JOIN sessions s ON s.id=e.session
         WHERE e.id>?1 AND s.audience='owner' AND e.kind IN ({SAID},{ANSWERED}) AND {WORDS}
         GROUP BY e.session,e.turn ORDER BY min(e.id) LIMIT ?3"
    )))?;
    let groups: Vec<(i64, i64, i64, i64, bool)> = sql(sql(stmt.query_map(params![cursor, since, looked as i64], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    }))?
    .collect())?;
    // Turns past those looked at may have messages before the last one's last.
    let mut bound = match groups.last() {
        Some(last) if groups.len() == looked => last.2 - 1,
        _ => i64::MAX,
    };
    let mut top = cursor;
    let mut turns = vec![];
    let mut messages = sql(db.prepare(&format!(
        "SELECT e.id,e.seq,e.kind,e.recorded,e.searchable,p.alias,CASE WHEN e.searchable='' THEN b.body END
         FROM events e JOIN payloads b ON b.id=e.payload LEFT JOIN projects p ON p.id=e.project
         WHERE e.session=?1 AND e.turn=?2 AND e.id>?3 AND e.kind IN ({SAID},{ANSWERED}) AND {WORDS}
         AND NOT EXISTS(SELECT 1 FROM suppression WHERE source=e.id) ORDER BY e.seq"
    )))?;
    for (session, turn, first, last, settled) in groups {
        top = top.max(last);
        if !settled || turns.len() >= most {
            bound = bound.min(first - 1);
            continue;
        }
        // Only the answer it ended with: what led there is in it, or was work.
        let answer: Option<i64> = sql(db
            .query_row(
                &format!("SELECT max(seq) FROM events WHERE session=?1 AND turn=?2 AND kind IN ({ANSWERED}) AND searchable!=''"),
                params![session, turn],
                |r| r.get(0),
            )
            .optional())?
        .flatten();
        let rows = sql(messages.query_map(params![session, turn, cursor], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?, r.get::<_, Option<String>>(5)?, r.get::<_, Option<String>>(6)?))
        }))?;
        let mut project = None;
        let mut said = vec![];
        for row in rows {
            let (id, seq, kind, recorded, searched, alias, body) = sql(row)?;
            let role = if kind.ends_with("assistant") { "assistant" } else { "user" };
            if sent.contains(&id) || role == "assistant" && Some(seq) != answer {
                continue;
            }
            let text = match body {
                Some(body) => crate::session::text_of(&serde_json::from_str(&body).unwrap_or_default()).trim().to_string(),
                None => searched,
            };
            if text.is_empty() {
                continue;
            }
            project = project.or(alias);
            said.push(Message { id, reference: format!("{session}#{seq}"), role, text, recorded: recorded.max(0) as u64 });
        }
        if !said.is_empty() {
            turns.push(Turn { id: format!("{session}:{turn}"), project, messages: said });
        }
    }
    Ok((turns, bound.min(top)))
}

/// The log of what was forgotten: references, one JSON object a line, never
/// what they said. Memory plugins learn of it from there.
pub fn forgotten_log(p: &Paths) -> PathBuf {
    p.home.join("memory-forgotten.jsonl")
}

/// Written while the change is under way, so that two of them can't mix. If
/// the change then doesn't happen, a plugin forgets more than it had to.
pub(super) fn note_forgotten(p: &Paths, hidden: &[(i64, i64)]) -> Result<()> {
    if hidden.is_empty() {
        return Ok(());
    }
    let mut references: Vec<String> = hidden.iter().map(|(s, q)| format!("{s}#{q}")).collect();
    references.sort();
    references.dedup();
    note(p, json!({"references": references}))
}

/// Everything: the archive was replaced.
pub(super) fn note_forgotten_all(p: &Paths) -> Result<()> {
    note(p, json!({"all": true}))
}

fn note(p: &Paths, entry: Value) -> Result<()> {
    let file = forgotten_log(p);
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(crate::os::O_NOFOLLOW)
        .open(&file)
        .map_err(|e| format!("{}: {e}", file.display()))?;
    f.write_all(format!("{entry}\n").as_bytes()).and_then(|()| f.sync_data()).map_err(|e| format!("{}: {e}", file.display()))
}

/// What was forgotten after `offset` (in bytes), and where that ends. A line
/// still being written waits for next time.
pub fn forgotten_since(p: &Paths, offset: u64) -> Result<(Vec<Value>, u64)> {
    let file = forgotten_log(p);
    let mut f = match OpenOptions::new().read(true).custom_flags(crate::os::O_NOFOLLOW).open(&file) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((vec![], 0)),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    let length = f.metadata().map_err(|e| e.to_string())?.len();
    // It was made again: all of it is news.
    let offset = if offset > length { 0 } else { offset };
    let mut text = String::new();
    f.seek(SeekFrom::Start(offset)).and_then(|_| f.read_to_string(&mut text)).map_err(|e| format!("{}: {e}", file.display()))?;
    let whole = text.rfind('\n').map_or(0, |i| i + 1);
    let entries = text[..whole].lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    Ok((entries, offset + whole as u64))
}

pub fn forgotten_end(p: &Paths) -> u64 {
    std::fs::metadata(forgotten_log(p)).map_or(0, |m| m.len())
}

/// Of these references, those that may come up here, and their dates: the
/// owner's messages, not forgotten, of this project or none (when one is
/// chosen), and not after `cutoff`.
pub fn citable(p: &Paths, project: Option<i64>, cutoff: Option<i64>, references: &[String]) -> Result<HashMap<String, u64>> {
    let db = open(p)?;
    let mut stmt = sql(db.prepare(&format!(
        "SELECT e.recorded FROM events e JOIN sessions s ON s.id=e.session
         WHERE e.session=?1 AND e.seq=?2 AND s.audience='owner' AND e.kind IN ({SAID},{ANSWERED})
         AND (?3 IS NULL OR e.project IS NULL OR e.project=?3) AND (?4 IS NULL OR e.recorded BETWEEN 1 AND ?4)
         AND NOT EXISTS(SELECT 1 FROM suppression WHERE source=e.id)"
    )))?;
    let mut out = HashMap::new();
    for reference in references {
        let Some((session, seq)) = reference.split_once('#') else { continue };
        let (Ok(session), Ok(seq)) = (session.parse::<i64>(), seq.parse::<i64>()) else { continue };
        if let Some(recorded) = sql(stmt.query_row(params![session, seq, project, cutoff], |r| r.get::<_, i64>(0)).optional())? {
            out.insert(reference.clone(), recorded.max(0) as u64);
        }
    }
    Ok(out)
}

/// The chosen project's name, and the number of the session `alias`, if it
/// was saved.
pub fn here(p: &Paths, project: Option<i64>, alias: &str) -> Result<(Option<String>, Option<i64>)> {
    let db = open(p)?;
    let name = match project {
        Some(id) => sql(db.query_row("SELECT alias FROM projects WHERE id=?1", [id], |r| r.get(0)).optional())?,
        None => None,
    };
    // As recall finds it, to leave it out.
    Ok((name, super::key(&db, p, alias)?))
}

/// The newest message's number.
pub fn last_event(p: &Paths) -> Result<i64> {
    sql(open(p)?.query_row("SELECT coalesce(max(id),0) FROM events", [], |r| r.get(0)))
}

/// About how many of the owner's turns have messages after `cursor` that
/// weren't given. Some may not be over yet.
pub fn waiting(p: &Paths, cursor: i64, sent: &HashSet<i64>) -> Result<usize> {
    // Looking doesn't make an archive.
    if !super::path(p).exists() {
        return Ok(0);
    }
    let db = open(p)?;
    let mut stmt = sql(db.prepare(&format!(
        "SELECT e.id,e.session,e.turn FROM events e JOIN sessions s ON s.id=e.session
         WHERE e.id>?1 AND s.audience='owner' AND e.kind IN ({SAID},{ANSWERED}) AND {WORDS}"
    )))?;
    let rows = sql(stmt.query_map([cursor], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))))?;
    let mut turns = HashSet::new();
    for row in rows {
        let (id, session, turn) = sql(row)?;
        if !sent.contains(&id) {
            turns.insert((session, turn));
        }
    }
    Ok(turns.len())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::tests::Home;
    use super::super::*;
    use super::{citable, forgotten_log, forgotten_since, note_forgotten_all, unsent};
    use serde_json::json;
    use std::collections::HashSet;
    use std::io::Write;

    /// A turn of `meta`'s session: messages, the kinds of their events first.
    /// `over`: it says it's over.
    pub(crate) fn turn(p: &Paths, meta: &mut Meta, messages: &[(&str, &str)], new: bool, over: bool) -> i64 {
        meta.turns += usize::from(new);
        let mut events: Vec<Event> = messages
            .iter()
            .map(|(kind, text)| Event::new(kind, json!({"role": if kind.contains("assistant") { "assistant" } else { "user" }, "content": text})))
            .collect();
        if over {
            events.push(Event::new("completed", json!({})));
        }
        let prj = project(&open(p).unwrap(), p).unwrap();
        save(p, meta, None, Save::Step { events: &events, new_turn: new, project: Some(prj), from: None, finished: Some(over) }).unwrap();
        key(&open(p).unwrap(), p, &meta.id).unwrap().unwrap()
    }

    pub(crate) fn reference(p: &Paths, text: &str) -> String {
        open(p).unwrap().query_row("SELECT session||'#'||seq FROM events WHERE searchable=?1", [text], |r| r.get(0)).unwrap()
    }

    fn given(turns: &[super::Turn]) -> Vec<(String, &'static str, String)> {
        turns.iter().flat_map(|t| t.messages.iter().map(|m| (t.id.clone(), m.role, m.text.clone()))).collect()
    }

    #[test]
    fn memory_plugins_get_each_finished_turn_once() {
        let home = Home::new();
        let p = home.workspace("ws");
        let mut chat = Meta::new("chat");
        let s = turn(&p, &mut chat, &[("user", "My dog is called Rex."), ("assistant", "Let me save that."), ("tool", "saved"), ("assistant", "Saved: your dog is Rex.")], true, true);
        turn(&p, &mut chat, &[("user", "And my cat is Tom.")], true, false);
        let mut room = Meta::new("room");
        room.audience = "matrix-room".into();
        turn(&p, &mut room, &[("user", "Someone else's secret.")], true, true);

        // What led to the answer isn't given, nor tool output, nor the turn still going, nor the room.
        let (turns, cursor) = unsent(&p, 0, &HashSet::new(), 16).unwrap();
        let first = format!("{s}:1");
        assert_eq!(given(&turns), [(first.clone(), "user", "My dog is called Rex.".into()), (first.clone(), "assistant", "Saved: your dog is Rex.".into())]);
        assert_eq!(turns[0].messages[0].reference, reference(&p, "My dog is called Rex."));
        assert!(turns[0].project.is_some() && turns[0].messages.iter().all(|m| m.recorded > 0));
        let mut sent: HashSet<i64> = turns.iter().flat_map(|t| t.messages.iter().map(|m| m.id)).collect();
        // The cursor waits for the unfinished turn.
        let (again, kept) = unsent(&p, cursor, &sent, 16).unwrap();
        assert!(again.is_empty(), "{:?}", given(&again));
        assert_eq!(kept, cursor);

        // Once it's over, it's given, and the cursor gets past everything.
        turn(&p, &mut chat, &[("assistant", "Tom, noted.")], false, true);
        let (turns, cursor) = unsent(&p, kept, &sent, 16).unwrap();
        let second = format!("{s}:2");
        assert_eq!(given(&turns), [(second.clone(), "user", "And my cat is Tom.".into()), (second, "assistant", "Tom, noted.".into())]);
        sent.extend(turns.iter().flat_map(|t| t.messages.iter().map(|m| m.id)));
        sent.retain(|id| *id > cursor);
        assert!(sent.is_empty(), "everything is behind the cursor");
        assert!(unsent(&p, cursor, &sent, 16).unwrap().0.is_empty());

        // A correction comes as more of the turn it corrects; the old message is forgotten.
        let old = reference(&p, "My dog is called Rex.");
        maintenance(&p, &["correct".into(), old.clone(), "My dog is called Max.".into()], false).unwrap();
        let (turns, _) = unsent(&p, cursor, &sent, 16).unwrap();
        assert_eq!(given(&turns), [(first, "user", "My dog is called Max.".into())]);
        let (forgotten, _) = forgotten_since(&p, 0).unwrap();
        assert_eq!(forgotten, [json!({"references": [old]})]);
    }

    #[test]
    fn a_turn_without_an_end_is_over_when_another_follows_or_after_a_while() {
        let home = Home::new();
        let p = home.workspace("ws");
        let mut chat = Meta::new("chat");
        turn(&p, &mut chat, &[("user", "First, cut off.")], true, false);
        assert!(unsent(&p, 0, &HashSet::new(), 16).unwrap().0.is_empty());
        turn(&p, &mut chat, &[("user", "Second, going.")], true, false);
        let (turns, cursor) = unsent(&p, 0, &HashSet::new(), 16).unwrap();
        assert_eq!(given(&turns).iter().map(|g| g.2.as_str()).collect::<Vec<_>>(), ["First, cut off."]);
        open(&p).unwrap().execute("UPDATE events SET recorded=recorded-3600", []).unwrap();
        let sent = turns.iter().flat_map(|t| t.messages.iter().map(|m| m.id)).collect();
        let (turns, _) = unsent(&p, cursor, &sent, 16).unwrap();
        assert_eq!(given(&turns).iter().map(|g| g.2.as_str()).collect::<Vec<_>>(), ["Second, going."]);
    }

    #[test]
    fn a_few_turns_at_a_time() {
        let home = Home::new();
        let p = home.workspace("ws");
        let mut chat = Meta::new("chat");
        for n in 0..5 {
            turn(&p, &mut chat, &[("user", &format!("Message {n}."))], true, true);
        }
        let (mut cursor, mut sent, mut all) = (0, HashSet::new(), vec![]);
        loop {
            let (turns, next) = unsent(&p, cursor, &sent, 2).unwrap();
            assert!(turns.len() <= 2);
            if turns.is_empty() && next == cursor {
                break;
            }
            all.extend(given(&turns).into_iter().map(|g| g.2));
            sent.extend(turns.iter().flat_map(|t| t.messages.iter().map(|m| m.id)));
            sent.retain(|id| *id > next);
            cursor = next;
        }
        assert_eq!(all, (0..5).map(|n| format!("Message {n}.")).collect::<Vec<_>>());
    }

    #[test]
    fn what_a_plugin_cites_must_be_able_to_come_up() {
        let home = Home::new();
        let p = home.workspace("ws");
        let other = home.workspace("other");
        let mut chat = Meta::new("chat");
        turn(&p, &mut chat, &[("user", "Here."), ("tool", "Tool output."), ("assistant", "Answer.")], true, true);
        let mut elsewhere = Meta::new("elsewhere");
        turn(&other, &mut elsewhere, &[("user", "In the other project.")], true, true);
        let mut room = Meta::new("room");
        room.audience = "matrix-room".into();
        turn(&p, &mut room, &[("user", "In a room.")], true, true);
        turn(&p, &mut chat, &[("user", "Forgotten.")], true, true);
        let gone = reference(&p, "Forgotten.");
        maintenance(&p, &["forget".into(), gone.clone()], false).unwrap();
        let all: Vec<String> = ["Here.", "Tool output.", "Answer.", "In the other project.", "In a room."].iter().map(|t| reference(&p, t)).chain([gone, "999#1".into(), "nonsense".into()]).collect();
        let here = project(&open(&p).unwrap(), &p).unwrap();
        let ok = |project, cutoff| {
            let found = citable(&p, project, cutoff, &all).unwrap();
            let mut refs: Vec<&String> = all.iter().filter(|r| found.contains_key(*r)).collect();
            refs.sort();
            refs.into_iter().cloned().collect::<Vec<_>>()
        };
        assert_eq!(ok(Some(here), None), [all[0].clone(), all[2].clone()]);
        assert_eq!(ok(None, None), [all[0].clone(), all[2].clone(), all[3].clone()]);
        // Not what was said after the day it asks about.
        assert!(ok(None, Some(1)).is_empty());
        assert!(citable(&p, None, None, &all).unwrap().values().all(|at| *at > 0));
    }

    #[test]
    fn the_log_of_what_was_forgotten() {
        let home = Home::new();
        let p = home.workspace("ws");
        assert_eq!(forgotten_since(&p, 0).unwrap(), (vec![], 0));
        note_forgotten_all(&p).unwrap();
        let (entries, end) = forgotten_since(&p, 0).unwrap();
        assert_eq!(entries, [json!({"all": true})]);
        // A line still being written waits.
        std::fs::OpenOptions::new().append(true).open(forgotten_log(&p)).unwrap().write_all(b"{\"references\":[\"1#").unwrap();
        assert_eq!(forgotten_since(&p, end).unwrap(), (vec![], end));
        std::fs::OpenOptions::new().append(true).open(forgotten_log(&p)).unwrap().write_all(b"2\"]}\n").unwrap();
        let (entries, later) = forgotten_since(&p, end).unwrap();
        assert_eq!(entries, [json!({"references": ["1#2"]})]);
        // Made again, shorter: it's all news.
        std::fs::write(forgotten_log(&p), "{\"all\":true}\n").unwrap();
        assert!(later > 13);
        assert_eq!(forgotten_since(&p, later).unwrap(), (vec![json!({"all": true})], 13));
    }
}
