//! The profile-wide SQLite archive. The working context is an ordered projection
//! over immutable payloads; the searchable transcript has independent event IDs.
use crate::paths::Paths;
use crate::session::{self, Meta};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use crate::os::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const OWNER: &str = "owner";
type Result<T> = std::result::Result<T, String>;

pub fn room(account: &str, chat: &str) -> String {
    format!("room:{account}/{chat}")
}

fn sql<T>(result: rusqlite::Result<T>) -> Result<T> {
    result.map_err(|e| format!("memory database: {e}"))
}

pub fn path(p: &Paths) -> PathBuf {
    p.home.join("memory.sqlite3")
}

fn open(p: &Paths) -> Result<Connection> {
    let file = path(p);
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(crate::os::O_NOFOLLOW)
        .open(&file)
    {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("{}: {e}", file.display())),
    }
    for name in [
        "memory.sqlite3",
        "memory.sqlite3-wal",
        "memory.sqlite3-shm",
        "memory.sqlite3-journal",
    ] {
        match fs::symlink_metadata(p.home.join(name)) {
            Ok(m) if !m.is_file() => return Err(format!("invalid memory database file {name}")),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{name}: {e}")),
        }
    }
    let mut db = sql(Connection::open_with_flags(
        file,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    ))?;
    sql(db.busy_timeout(Duration::from_secs(5)))?;
    sql(db.execute_batch(
        "PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;",
    ))?;
    let version: i64 = sql(db.pragma_query_value(None, "user_version", |r| r.get(0)))?;
    if version == 0 {
        // This doesn't wait for others that are doing the same.
        let end = std::time::Instant::now() + Duration::from_secs(5);
        let mode: String = loop {
            match db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0)) {
                Err(e)
                    if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy)
                        && std::time::Instant::now() < end =>
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                result => break sql(result)?,
            }
        };
        if mode != "wal" {
            return Err(
                "memory database requires a local filesystem with SQLite WAL support".into(),
            );
        }
        let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
        if sql(tx.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0)))? == 0 {
            sql(tx.execute_batch(include_str!("schema.sql")))?;
            sql(tx.pragma_update(None, "user_version", 1))?;
        }
        sql(tx.commit())?;
    } else if version != 1 {
        return Err(format!("unsupported memory schema {version}"));
    }
    Ok(db)
}

fn workspace(p: &Paths) -> Result<&str> {
    p.root
        .to_str()
        .ok_or_else(|| "memory requires a UTF-8 workspace path".into())
}

fn project(db: &Connection, p: &Paths) -> Result<i64> {
    let root = workspace(p)?;
    if let Some(id) = sql(db
        .query_row("SELECT id FROM projects WHERE workspace=?1", [root], |r| {
            r.get(0)
        })
        .optional())?
    {
        return Ok(id);
    }
    let alias = p.root.file_name().and_then(|v| v.to_str()).unwrap_or(root);
    sql(db.execute(
        "INSERT INTO projects(workspace,alias) VALUES(?1,?2) ON CONFLICT(workspace) DO NOTHING",
        params![root, alias],
    ))?;
    sql(
        db.query_row("SELECT id FROM projects WHERE workspace=?1", [root], |r| {
            r.get(0)
        }),
    )
}

fn key(db: &Connection, p: &Paths, alias: &str) -> Result<Option<i64>> {
    sql(db.query_row(
        "SELECT s.id FROM sessions s JOIN projects p ON p.id=s.project WHERE p.workspace=?1 AND s.alias=?2",
        params![workspace(p)?, alias], |r| r.get(0)).optional())
}

fn check_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 96
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err("invalid session ID".into());
    }
    Ok(())
}

fn payload(tx: &Transaction<'_>, id: i64, value: &Value) -> Result<i64> {
    let body = value.to_string();
    let digest = Sha256::digest(body.as_bytes());
    sql(tx.execute(
        "INSERT INTO payloads(session,digest,body) VALUES(?1,?2,?3) ON CONFLICT DO NOTHING",
        params![id, &digest[..], body],
    ))?;
    sql(tx.query_row(
        "SELECT id FROM payloads WHERE session=?1 AND digest=?2",
        params![id, &digest[..]],
        |r| r.get(0),
    ))
}

pub struct Event {
    kind: String,
    message: Value,
    recorded: u64,
    actor: Option<String>,
    external_id: Option<String>,
}

impl Event {
    pub fn new(kind: &str, message: Value) -> Self {
        Self {
            kind: kind.into(),
            message,
            recorded: session::now(),
            actor: None,
            external_id: None,
        }
    }

    pub fn with_origin(mut self, actor: Option<String>, external_id: Option<String>) -> Self {
        self.actor = actor;
        self.external_id = external_id;
        self
    }

    fn search_text(&self) -> String {
        if !matches!(
            self.kind.as_str(),
            "user"
                | "assistant"
                | "tool"
                | "tool-text"
                | "check"
                | "legacy-user"
                | "legacy-assistant"
                | "legacy-tool"
                | "legacy-summary"
                | "summary"
                | "correction"
        ) {
            return String::new();
        }
        let text = session::text_of(&self.message);
        session::clip(text.trim(), 12_000)
    }
}

fn append(
    tx: &Transaction<'_>,
    id: i64,
    turn: i64,
    project: Option<i64>,
    events: &[Event],
) -> Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    let seq: i64 = sql(tx.query_row(
        "SELECT COALESCE(MAX(seq),0) FROM events WHERE session=?1",
        [id],
        |r| r.get(0),
    ))?;
    for (index, event) in events.iter().enumerate() {
        let body = payload(tx, id, &event.message)?;
        sql(tx.execute(
            "INSERT INTO events(session,seq,turn,project,recorded,kind,actor,external_id,payload,searchable)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![id, seq + index as i64 + 1, turn, project, event.recorded as i64, event.kind, event.actor, event.external_id, body, event.search_text()]))?;
    }
    Ok(())
}

fn update_projection(
    tx: &Transaction<'_>,
    id: i64,
    messages: &[Value],
    from: Option<usize>,
) -> Result<()> {
    let previous = if from.is_none() {
        projection(tx, id)?
    } else {
        Vec::new()
    };
    let mut len = 0;
    for value in messages.iter().filter(|m| m["role"] != "system") {
        let changed = match from {
            Some(from) => len >= from,
            None => previous.get(len) != Some(value),
        };
        if changed {
            let body = payload(tx, id, value)?;
            sql(tx.execute("INSERT INTO projection VALUES(?1,?2,?3) ON CONFLICT(session,position) DO UPDATE SET payload=excluded.payload WHERE payload!=excluded.payload",
                params![id, len as i64, body]))?;
        }
        len += 1;
    }
    sql(tx.execute(
        "DELETE FROM projection WHERE session=?1 AND position>=?2",
        params![id, len as i64],
    ))?;
    Ok(())
}

fn projection(db: &Connection, id: i64) -> Result<Vec<Value>> {
    let mut stmt = sql(db.prepare(
        "SELECT b.body FROM projection x JOIN payloads b ON b.id=x.payload WHERE x.session=?1 ORDER BY x.position"))?;
    let rows = sql(stmt.query_map([id], |r| r.get::<_, String>(0)))?;
    rows.map(|row| decode(&sql(row)?)).collect()
}

fn decode<T: serde::de::DeserializeOwned>(value: &str) -> Result<T> {
    serde_json::from_str(value).map_err(|e| format!("invalid stored memory JSON: {e}"))
}

fn read_legacy(p: &Paths, alias: &str) -> Result<Vec<u8>> {
    check_id(alias)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(crate::os::O_NOFOLLOW | crate::os::O_NONBLOCK)
        .open(p.sessions().join(format!("{alias}.jsonl")))
        .map_err(|e| format!("session {alias}: {e}"))?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(format!("session {alias} is not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(256 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 256 * 1024 * 1024 {
        return Err(format!(
            "legacy session {alias} exceeds the import size limit"
        ));
    }
    Ok(bytes)
}

fn import_tx(
    tx: &Transaction<'_>,
    p: &Paths,
    alias: &str,
    bytes: &[u8],
    audience: &str,
) -> Result<i64> {
    let mut lines = std::str::from_utf8(bytes)
        .map_err(|e| e.to_string())?
        .lines();
    let mut meta: Meta = decode(lines.next().unwrap_or(""))?;
    if meta.id != alias {
        return Err(format!(
            "legacy file {alias} contains session ID {}",
            meta.id
        ));
    }
    let messages: Vec<Value> = lines
        .filter(|v| !v.trim().is_empty())
        .map(decode)
        .collect::<Result<_>>()?;
    let project = project(tx, p)?;
    let digest = Sha256::digest(bytes);
    let existing: Option<Vec<u8>> = sql(tx
        .query_row(
            "SELECT digest FROM imports WHERE workspace=?1 AND alias=?2",
            params![workspace(p)?, alias],
            |r| r.get(0),
        )
        .optional())?;
    if let Some(prior) = existing {
        if prior != digest[..] {
            return Err(format!("legacy session {alias} changed since import"));
        }
        return key(tx, p, alias)?.ok_or_else(|| format!("session {alias} was deleted"));
    }
    let deleted: bool = sql(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM deleted_sessions WHERE workspace=?1 AND alias=?2)",
        params![workspace(p)?, alias],
        |r| r.get(0),
    ))?;
    if deleted {
        return Err(format!("session {alias} was deleted"));
    }
    meta.audience = audience.to_owned();
    sql(tx.execute("INSERT INTO sessions(project,alias,audience,updated,metadata,turn) VALUES(?1,?2,?3,?4,?5,?6)",
        params![project, alias, audience, meta.updated as i64, serde_json::to_string(&meta).map_err(|e| e.to_string())?, meta.turns as i64]))?;
    let id = tx.last_insert_rowid();
    let mut turn = 0;
    if !meta.summary.is_empty() {
        let mut event = Event::new(
            "legacy-summary",
            serde_json::json!({"role":"assistant","content":meta.summary}),
        );
        event.recorded = 0;
        append(tx, id, turn, Some(project), &[event])?;
    }
    for message in &messages {
        if message["role"] == "user" {
            turn += 1;
        }
        let mut event = Event::new(
            &format!("legacy-{}", message["role"].as_str().unwrap_or("unknown")),
            message.clone(),
        );
        event.recorded = 0;
        append(tx, id, turn, Some(project), &[event])?;
    }
    update_projection(tx, id, &messages, Some(0))?;
    sql(tx.execute(
        "INSERT INTO jobs(session,turn) SELECT DISTINCT session,turn FROM events WHERE session=?1 AND searchable!=''
         ON CONFLICT DO NOTHING",
        [id],
    ))?;
    sql(tx.execute(
        "INSERT INTO imports VALUES(?1,?2,?3)",
        params![workspace(p)?, alias, &digest[..]],
    ))?;
    Ok(id)
}

/// Where an older session came from.
enum Origin {
    Terminal,
    Chat(String),
    /// The workspace also serves chats, and nothing says which it was.
    Unknown,
}

fn origin(p: &Paths, alias: &str) -> Origin {
    let raw = match fs::read_to_string(p.sessions().join("chats.json")) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Origin::Terminal,
        Err(_) => return Origin::Unknown,
    };
    let map: std::collections::HashMap<String, String> = match serde_json::from_str(&raw) {
        Ok(map) => map,
        Err(_) => return Origin::Unknown,
    };
    let mut chats = map.into_iter().filter(|(_, id)| id == alias).map(|(chat, _)| chat);
    match (chats.next(), chats.next()) {
        (Some(chat), None) => Origin::Chat(chat),
        _ => Origin::Unknown,
    }
}

pub fn import(p: &Paths, alias: &str, audience: &str, routed_room: Option<&str>) -> Result<i64> {
    import_as(p, alias, audience, routed_room, false)
}

/// `mine`: the owner says that it's theirs.
fn import_as(
    p: &Paths,
    alias: &str,
    audience: &str,
    routed_room: Option<&str>,
    mine: bool,
) -> Result<i64> {
    let mut db = open(p)?;
    if let Some(id) = key(&db, p, alias)? {
        if mine {
            adopt(p, &mut db, alias, id)?;
        }
        return Ok(id);
    }
    let bytes = read_legacy(p, alias)?;
    // A legacy room mapping is enough for room-local continuation, never an owner identity.
    let scope = match (origin(p, alias), routed_room) {
        (Origin::Chat(stored), Some(requested)) if stored == requested && audience != OWNER => audience,
        (Origin::Terminal, None) if audience == OWNER => OWNER,
        (_, None) if audience == OWNER && mine => OWNER,
        (Origin::Chat(_) | Origin::Unknown, None) if audience == OWNER => {
            return Err(format!("may be from a chat with others. If it was yours alone: ezharness memory import {alias}"));
        }
        _ => return Err("no legacy session available to this audience".into()),
    };
    let _claim = session::legacy_claim(p, alias)?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let id = import_tx(&tx, p, alias, &bytes, scope)?;
    sql(tx.commit())?;
    wake(p);
    Ok(id)
}

/// The owner says that this conversation was theirs alone.
fn adopt(p: &Paths, db: &mut Connection, alias: &str, id: i64) -> Result<()> {
    let _claim = session::claim(p, alias)?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let header: String = sql(tx.query_row("SELECT metadata FROM sessions WHERE id=?1", [id], |r| r.get(0)))?;
    let mut meta: Meta = decode(&header)?;
    if meta.audience != OWNER {
        meta.audience = OWNER.into();
        let header = serde_json::to_string(&meta).map_err(|e| e.to_string())?;
        sql(tx.execute(
            "UPDATE sessions SET audience=?1,metadata=?2,revision=revision+1 WHERE id=?3",
            params![OWNER, header, id],
        ))?;
    }
    sql(tx.commit())
}

/// Session files of an older version in this workspace.
fn legacy_files(p: &Paths) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(p.sessions())
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|f| f.extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|f| Some(f.file_stem()?.to_str()?.to_owned()))
        .collect();
    names.sort();
    names
}

/// Import the terminal's older sessions. Returns the ones that weren't, and why.
pub fn import_all(p: &Paths) -> Result<Vec<(String, String)>> {
    if legacy_files(p).is_empty() {
        return Ok(vec![]);
    }
    let names = not_imported(&open(p)?, p)?;
    Ok(names
        .into_iter()
        .filter_map(|name| import(p, &name, OWNER, None).err().map(|why| (name, why)))
        .collect())
}

fn not_imported(db: &Connection, p: &Paths) -> Result<Vec<String>> {
    let known: std::collections::HashSet<String> = {
        let mut stmt = sql(db.prepare(
            "SELECT s.alias FROM sessions s JOIN projects p ON p.id=s.project WHERE p.workspace=?1
             UNION SELECT alias FROM deleted_sessions WHERE workspace=?1",
        ))?;
        sql(sql(stmt.query_map([workspace(p)?], |r| r.get(0)))?.collect())?
    };
    Ok(legacy_files(p).into_iter().filter(|name| !known.contains(name)).collect())
}

fn import_report(p: &Paths, mine: &[String]) -> Result<String> {
    for alias in mine {
        check_id(alias)?;
        import_as(p, alias, OWNER, None, true)?;
    }
    let mut left = import_all(p)?;
    // An older version may have gone on with a session since.
    let db = open(p)?;
    for alias in legacy_files(p) {
        let imported: Option<Vec<u8>> = sql(db
            .query_row(
                "SELECT digest FROM imports WHERE workspace=?1 AND alias=?2",
                params![workspace(p)?, alias],
                |r| r.get(0),
            )
            .optional())?;
        if let Some(imported) = imported
            && key(&db, p, &alias)?.is_some()
            && read_legacy(p, &alias).is_ok_and(|now| Sha256::digest(&now)[..] != imported)
        {
            left.push((alias, "changed since it was imported. Only what it was then is remembered".into()));
        }
    }
    let mut stmt = sql(db.prepare(
        "SELECT s.alias FROM sessions s JOIN projects p ON p.id=s.project
         WHERE p.workspace=?1 AND s.audience!='owner' ORDER BY s.updated DESC",
    ))?;
    for alias in sql(stmt.query_map([workspace(p)?], |r| r.get::<_, String>(0)))? {
        let alias = sql(alias)?;
        let why = format!("belongs to a chat. If it was yours alone: ezharness memory import {alias}");
        left.push((alias, why));
    }
    let mut out = format!("{} owner sessions in this workspace", list(p, OWNER)?.len());
    for (alias, why) in left {
        out.push_str(&format!("\n{alias}: {why}"));
    }
    Ok(out)
}

pub fn load(p: &Paths, alias: &str, audience: &str) -> Result<(Meta, Vec<Value>, i64)> {
    let mut db = open(p)?;
    let tx = sql(db.transaction())?;
    let id = key(&tx, p, alias)?.ok_or_else(|| format!("session {alias} has not been imported"))?;
    let (meta, revision): (String, i64) = sql(tx
        .query_row(
            "SELECT metadata,revision FROM sessions WHERE id=?1 AND audience=?2",
            params![id, audience],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional())?
    .ok_or("session unavailable to this audience")?;
    Ok((decode(&meta)?, projection(&tx, id)?, revision))
}

/// The kind of a message that a program gave the agent (`ezharness tell`).
/// Memory only looks for what the user said, so it doesn't learn from these.
pub const TOLD: &str = "told";

/// Something that the user typed.
pub struct Typed {
    pub at: u64,
    pub said: String,
    /// They said it in a voice note.
    pub spoken: bool,
    /// The end of what they were answering.
    pub before: Option<String>,
}

/// What the user typed last in a conversation, oldest first. While it works on
/// what a program told it, only what they typed since: what they allowed before
/// wasn't about that.
pub fn typed(p: &Paths, alias: &str, limit: usize) -> Result<Vec<Typed>> {
    const END: usize = 700;
    let end = |s: &str| {
        let skip = s.chars().count().saturating_sub(END);
        s.chars().skip(skip).collect::<String>()
    };
    let db = open(p)?;
    let Some(id) = key(&db, p, alias)? else {
        return Ok(vec![]);
    };
    let mut stmt = sql(db.prepare(
        "SELECT e.seq,e.turn,e.recorded,b.body FROM events e JOIN payloads b ON b.id=e.payload
         WHERE e.session=?1 AND e.kind='user' AND json_extract(b.body,'$.typed')=1
         AND e.seq>COALESCE((SELECT MAX(t.seq) FROM events t WHERE t.session=?1 AND t.kind='told'
           AND NOT EXISTS(SELECT 1 FROM events u WHERE u.session=?1 AND u.kind='user' AND u.turn>t.turn)),0) ORDER BY e.seq DESC LIMIT ?2",
    ))?;
    let rows = sql(stmt.query_map(params![id, limit as i64], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?))
    }))?;
    let mut found = vec![];
    for row in rows {
        let (seq, turn, at, body) = sql(row)?;
        let v: Value = decode(&body)?;
        if v["typed"] != true {
            continue;
        }
        let (said, before) = match v["answer"].as_str() {
            Some(answer) => (answer.to_string(), v["asked"].as_str().map(end)),
            None => {
                // What they saw before is how the turn before this one ended.
                let before: Option<String> = sql(db
                    .query_row(
                        "SELECT b.body FROM events e JOIN payloads b ON b.id=e.payload
                         WHERE e.session=?1 AND e.kind='assistant' AND e.turn<?2
                         AND NOT EXISTS(SELECT 1 FROM events u WHERE u.session=?1 AND u.turn=?2 AND u.kind='user' AND u.seq<?3)
                         ORDER BY e.seq DESC LIMIT 1",
                        params![id, turn, seq],
                        |r| r.get(0),
                    )
                    .optional())?;
                let before = before.map(|b| decode::<Value>(&b)).transpose()?.map(|b| end(session::text_of(&b).trim()));
                (session::text_of(&v), before.filter(|b| !b.is_empty()))
            }
        };
        found.push(Typed { at: at.max(0) as u64, said, spoken: v["spoken"] == true, before });
    }
    found.reverse();
    Ok(found)
}

pub fn revision(p: &Paths, alias: &str) -> Result<Option<i64>> {
    let db = open(p)?;
    match key(&db, p, alias)? {
        Some(id) => sql(
            db.query_row("SELECT revision FROM sessions WHERE id=?1", [id], |r| {
                r.get(0)
            }),
        )
        .map(Some),
        None => Ok(None),
    }
}

pub fn list(p: &Paths, audience: &str) -> Result<Vec<Meta>> {
    let db = open(p)?;
    let mut stmt = sql(db.prepare(
        "SELECT s.metadata FROM sessions s JOIN projects p ON s.project=p.id
        WHERE p.workspace=?1 AND s.audience=?2 ORDER BY s.updated DESC, s.id DESC",
    ))?;
    let rows = sql(stmt.query_map(params![workspace(p)?, audience], |r| r.get::<_, String>(0)))?;
    rows.map(|v| decode(&sql(v)?)).collect()
}

pub enum Save<'a> {
    Step {
        events: &'a [Event],
        new_turn: bool,
        project: Option<i64>,
        from: Option<usize>,
        finished: Option<bool>,
    },
    State,
    Snapshot,
}

pub fn save(p: &Paths, meta: &Meta, messages: Option<&[Value]>, mode: Save<'_>) -> Result<()> {
    check_id(&meta.id)?;
    let mut db = open(p)?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let prj = project(&tx, p)?;
    let deleted: bool = sql(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM deleted_sessions WHERE workspace=?1 AND alias=?2)",
        params![workspace(p)?, meta.id],
        |r| r.get(0),
    ))?;
    if deleted {
        return Err("this session was deleted".into());
    }
    let header = serde_json::to_string(meta).map_err(|e| e.to_string())?;
    sql(tx.execute("INSERT INTO sessions(project,alias,audience,updated,metadata) VALUES(?1,?2,?3,?4,?5) ON CONFLICT DO NOTHING",
        params![prj, meta.id, meta.audience, meta.updated as i64, header]))?;
    let (id, turn, audience, summary): (i64, i64, String, Option<String>) = sql(tx.query_row(
        "SELECT id,turn,audience,json_extract(metadata,'$.summary') FROM sessions WHERE project=?1 AND alias=?2",
        params![prj, meta.id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    ))?;
    if audience != meta.audience {
        return Err("cannot change the audience of an existing session".into());
    }
    let mut next_turn = turn;
    let mut from = None;
    match mode {
        Save::Step {
            events,
            new_turn,
            project,
            from: cursor,
            finished,
        } => {
            next_turn += i64::from(new_turn);
            append(&tx, id, next_turn, project, events)?;
            from = cursor;
            if finished == Some(true) {
                sql(tx.execute(
                    "INSERT INTO jobs(session,turn) VALUES(?1,?2) ON CONFLICT DO NOTHING",
                    params![id, next_turn],
                ))?;
            }
        }
        Save::Snapshot if turn == 0 => {
            let previous_count: i64 = sql(tx.query_row(
                "SELECT count(*) FROM projection WHERE session=?1",
                [id],
                |r| r.get(0),
            ))?;
            for message in messages
                .unwrap_or_default()
                .iter()
                .filter(|m| m["role"] != "system")
                .skip(previous_count as usize)
            {
                append(
                    &tx,
                    id,
                    0,
                    Some(prj),
                    &[Event::new(
                        message["role"].as_str().unwrap_or("unknown"),
                        message.clone(),
                    )],
                )?;
            }
        }
        _ => {}
    }
    // A new summary of what was compacted: dated, and found like a message.
    if !meta.summary.trim().is_empty() && summary.as_deref() != Some(meta.summary.as_str()) {
        let event = Event::new("summary", serde_json::json!({"role":"assistant","content":meta.summary}));
        append(&tx, id, next_turn, Some(prj), &[event])?;
    }
    if let Some(messages) = messages {
        update_projection(&tx, id, messages, from)?;
    }
    sql(tx.execute(
        "UPDATE sessions SET updated=?1,metadata=?2,revision=revision+1,turn=?3 WHERE id=?4",
        params![meta.updated as i64, header, next_turn, id],
    ))?;
    sql(tx.commit())
}

mod chats;
mod onnx;
mod recall;
pub mod share;
mod worker;
pub use recall::{archive, evidence, recall, recall_dates, search, session_page, terms, Order, Span};
pub use worker::{learn_with_chat, learning_mode, learns, search_mode, semantic, wake};

pub fn active_project(p: &Paths, ctl: &crate::rt::Controls) -> Result<Option<i64>> {
    if let Some(project) = *crate::rt::lock(&ctl.memory_turn_project) {
        return Ok(Some(project));
    }
    if let Some(project) = *crate::rt::lock(&ctl.memory_project) {
        return Ok(Some(project));
    }
    if crate::rt::lock(&ctl.audience).as_str() != OWNER || ctl.remote {
        return Ok(None);
    }
    project(&open(p)?, p).map(Some)
}

/// The project that a private chat is about, after choosing `alias` if there is
/// one. `all` goes back to every project.
pub fn select_project(p: &Paths, dm: &str, alias: Option<&str>) -> Result<Option<(i64, String)>> {
    let db = open(p)?;
    if alias == Some("all") {
        sql(db.execute("DELETE FROM dm_projects WHERE audience=?1", [dm]))?;
    } else if let Some(alias) = alias {
        let mut stmt = sql(db.prepare(
            "SELECT id, alias FROM projects WHERE alias=?1 OR workspace=?1 ORDER BY id LIMIT 2",
        ))?;
        let choices = sql(sql(stmt.query_map([alias], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        }))?
        .collect::<rusqlite::Result<Vec<_>>>())?;
        let [(id, _)] = choices.as_slice() else {
            return Err(if choices.is_empty() {
                "unknown project; open it in the terminal first"
            } else {
                "ambiguous project; use its full workspace path"
            }
            .into());
        };
        sql(db.execute("INSERT INTO dm_projects VALUES(?1,?2) ON CONFLICT(audience) DO UPDATE SET project=excluded.project", params![dm,id]))?;
    }
    selected_project(&db, dm)
}

fn selected_project(db: &Connection, dm: &str) -> Result<Option<(i64, String)>> {
    sql(db.query_row("SELECT p.id,p.alias FROM dm_projects c JOIN projects p ON p.id=c.project WHERE c.audience=?1",
        [dm], |r| Ok((r.get(0)?, r.get(1)?))).optional())
}

/// The current recall scope. An explicit search is profile-wide for the owner.
pub fn status(p: &Paths, dm: Option<&str>, chat_learning: bool) -> Result<String> {
    let local_link = || match matrix_link(p) {
        Ok(Some(_)) => "Configured. Confirm from the verified direct chat with !memory status.",
        Ok(None) => "Off. Use ezharness memory link-matrix after verifying your Matrix device.",
        Err(_) => "Invalid or unreadable. Review ezharness memory link-matrix.",
    };
    let link = if dm.is_some() { "Verified in this chat." } else { local_link() };
    let mut scope = if dm.is_some() { "All your projects. Narrow it with !project <name>.".into() } else { "This terminal workspace".into() };
    let mut archive = "No memory archive yet.".into();
    if !fs::symlink_metadata(path(p)).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        let db = sql(Connection::open_with_flags(path(p), OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW))?;
        sql(db.busy_timeout(Duration::from_secs(2)))?;
        let selection: Option<(i64, String)> = match dm {
            Some(dm) => selected_project(&db, dm)?,
            None => sql(db.query_row("SELECT id, alias FROM projects WHERE workspace=?1", [workspace(p)?],
                |r| Ok((r.get(0)?, r.get(1)?))).optional())?,
        };
        // A terminal that has no project yet only has what isn't from any.
        let id = selection.as_ref().map(|(id, _)| *id).or(dm.is_none().then_some(0));
        if let Some((_, alias)) = selection {
            let alias = alias.escape_debug().to_string();
            scope = format!("Project {}, and what isn't about a project", if dm.is_some() { crate::gateway::escape_text(&alias) } else { alias });
        }
        let (sessions, claims, queued, exhausted): (i64, i64, i64, i64) = sql(db.query_row(
            "WITH turns AS (
                SELECT DISTINCT e.session,e.turn FROM events e JOIN sessions s ON s.id=e.session
                WHERE (?1 IS NULL OR e.project IS NULL OR e.project=?1) AND s.audience='owner'
            ), pending AS (
                SELECT j.attempt FROM jobs j JOIN turns t USING (session,turn)
            )
            SELECT (SELECT count(DISTINCT session) FROM turns),
                   (SELECT count(*) FROM claims c JOIN sessions s ON s.id=c.session
                    WHERE (?1 IS NULL OR c.project IS NULL OR c.project=?1) AND s.audience='owner'),
                   (SELECT count(*) FROM pending WHERE attempt < ?2),
                   (SELECT count(*) FROM pending WHERE attempt >= ?2)",
            params![id, worker::TRIES], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))))?;
        archive = format!("{sessions} sessions · {claims} learned claims · {queued} queued for indexing or learning");
        if exhausted > 0 {
            archive.push_str(&format!(" · {exhausted} need retry: ezharness memory drain"));
        }
        // Chats can't import, so it's only said in a terminal.
        let old = if dm.is_some() { 0 } else { not_imported(&db, p)?.len() };
        if old > 0 {
            archive.push_str(&format!("\n{} not imported. See: ezharness memory import", crate::gateway::plural(old, "older session file")));
        }
    }
    Ok(format!(
        "Default recall scope: {scope}\nMatrix link: {link}\n{archive}\n{}\n{}\n\nSearch the owner archive with memory search <words> and open a citation with memory source <ref>.",
        search_mode(p),
        learning_mode(p, chat_learning),
    ))
}

pub fn backup(p: &Paths, dest: &Path) -> Result<()> {
    let db = open(p)?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dest)
        .map_err(|e| format!("backup: {e}"))?;
    sql(db.backup("main", dest, None::<fn(rusqlite::backup::Progress)>))?;
    let copy = sql(Connection::open_with_flags(
        dest,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    ))?;
    let integrity: String = sql(copy.pragma_query_value(None, "integrity_check", |r| r.get(0)))?;
    if integrity != "ok"
        || sql(
            copy.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
                r.get::<_, i64>(0)
            }),
        )? != 0
    {
        return Err("backup failed integrity checks".into());
    }
    Ok(())
}

/// What the owner can do from a conversation.
pub fn command(p: &Paths, input: &str, dm: Option<&str>, chat_learning: bool) -> Result<String> {
    let (what, rest) = input.trim().split_once(char::is_whitespace).unwrap_or((input.trim(), ""));
    let rest = rest.trim();
    let args: Vec<String> = match (what, rest.split_once(char::is_whitespace)) {
        ("" | "status", _) if rest.is_empty() => return status(p, dm, chat_learning),
        ("search" | "source" | "inspect" | "forget", _) if !rest.is_empty() => vec![what.into(), rest.into()],
        ("correct", Some((name, text))) => vec![what.into(), name.into(), text.trim().into()],
        _ => return Err("memory commands: status · search <words> · source <12#3> · inspect <claim> · forget <claim or 12#3> · correct <claim or 12#3> <text>".into()),
    };
    maintenance(p, &args, chat_learning)
}

pub fn maintenance(p: &Paths, args: &[String], chat_learning: bool) -> Result<String> {
    match args {
        [cmd] if cmd == "status" => status(p, None, chat_learning),
        [cmd, mine @ ..] if cmd == "import" => import_report(p, mine),
        [cmd, file] if cmd == "import-chats" => chats::import_chats(p, file),
        [cmd, bot, peer] if cmd == "link-matrix" => {
            if !crate::gateway::valid_user_id(bot) || !crate::gateway::valid_user_id(peer) || bot == peer {
                return Err("provide distinct full Matrix IDs for the bot and owner".into());
            }
            let body=serde_json::to_vec(&(bot,peer)).map_err(|e|e.to_string())?;
            crate::paths::write_atomic(&p.home.join("memory-matrix-owner.json"),&body).map_err(|e|e.to_string())?;
            Ok("Matrix owner link saved. In the encrypted direct chat, send !memory status to confirm verification, then !project <name> to select recall scope.".into())
        }
        [cmd] if cmd == "unlink-matrix" => {
            match fs::remove_file(p.home.join("memory-matrix-owner.json")) {
                Ok(_) => {}
                Err(e) if e.kind()==std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.to_string()),
            }
            Ok("Removed the Matrix owner link".into())
        }
        [cmd, dest] if cmd == "backup" => {
            backup(p, Path::new(dest))?;
            Ok(format!("Backup written to {dest}"))
        }
        [cmd] if cmd == "doctor" => worker::doctor(p),
        [cmd] if cmd == "reindex" => reindex(p),
        [cmd, source] if cmd == "restore" => {
            restore(p,Path::new(source))?;
            Ok("Restored the backup into this profile".into())
        }
        [cmd, id, dest] if cmd == "export-legacy" => {
            export_legacy(p,id,Path::new(dest))?;
            Ok(format!("Legacy resume snapshot written to {dest}"))
        }
        [cmd, alias] if cmd == "project" => {
            if alias.trim().is_empty() || alias.trim()!=alias { return Err("project alias must be nonempty".into()); }
            let db=open(p)?;
            let id=project(&db,p)?;
            sql(db.execute("UPDATE projects SET alias=?1 WHERE id=?2",params![alias,id]))?;
            Ok(format!("Registered {} as {alias}",p.root.display()))
        }
        [cmd, query] if cmd == "search" => search(p,OWNER,query,"",8,Span::default(),Order::Best),
        [cmd, reference] if cmd == "source" => evidence(p,OWNER,reference),
        [cmd] if cmd == "probe" => probe_with(p, &|_, _, native| native().map(|e| (e, None))),
        [cmd] if cmd == "drain" => worker::drain_all(p),
        [cmd, id] if cmd == "inspect" => recall::inspect(p, id),
        [cmd, id] if cmd == "forget" => recall::forget(p, id),
        [cmd, id, text] if cmd == "correct" => recall::correct(p, id, text),
        [cmd, id] if cmd == "delete-session" => delete_session(p, id),
        _ => Err(match args.first() { Some(cmd) => format!("`memory {cmd}` isn't complete, or isn't a command. `ezharness memory --help` lists them"), None => HELP.into() }),
    }
}

pub const HELP: &str = "\
ezharness [-C DIR] memory COMMAND

Look something up
  status                      what it remembers, and how it's set up
  search \"WORDS\"              find something you said
  source REF                  the original of a result, like 12#3
  inspect CLAIM               something it learned, and where from

Change it
  correct CLAIM-OR-REF TEXT   put it right
  forget CLAIM-OR-REF         forget it
  delete-session ID           delete a conversation

Your chats and projects
  project ALIAS               name this project
  link-matrix BOT OWNER       use the same memory in your Matrix chat
  unlink-matrix               stop that
  import [ID…]                take in older sessions
  import-chats FILE           take in chats from another assistant

Look after it
  backup PATH                 save a copy
  restore PATH                put a copy back
  export-legacy ID PATH       save a session as an older version wants it
  doctor                      check it
  drain                       learn from what's waiting, now
  reindex                     rebuild the search
  plugin NAME export | forget-all | start-over
                              the same for a memory plugin";

fn delete_session(p: &Paths, alias: &str) -> Result<String> {
    let _claim = session::claim(p, alias)?;
    let mut db = open(p)?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let id = key(&tx, p, alias)?.ok_or("no such session in this workspace")?;
    share::note_forgotten(p, &recall::hide_session(&tx, id)?)?;
    let deleted = sql(tx.execute(
        "DELETE FROM sessions WHERE id=?1 AND audience='owner'",
        [id],
    ))?;
    if deleted != 1 {
        return Err("session unavailable".into());
    }
    sql(tx.execute(
        "INSERT INTO deleted_sessions VALUES (?1,?2) ON CONFLICT DO NOTHING",
        params![workspace(p)?, alias],
    ))?;
    sql(tx.commit())?;
    // So that it isn't left in the log until something else is written.
    let _ = db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    let mut out = "Deleted active session and derived records. Existing backups and exported copies retain their contents.".to_string();
    let legacy = p.sessions().join(format!("{alias}.jsonl"));
    if legacy.exists() {
        out.push_str(&format!(" So does its file from an older version: {}", legacy.display()));
    }
    Ok(out)
}

pub fn matrix_link(p: &Paths) -> Result<Option<(String, String)>> {
    let file = p.home.join("memory-matrix-owner.json");
    let mut file = match OpenOptions::new().read(true).custom_flags(crate::os::O_NOFOLLOW | crate::os::O_NONBLOCK).open(file) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("cannot open the Matrix owner link".into()),
    };
    if !file.metadata().is_ok_and(|m| m.is_file() && m.len() <= 8192) {
        return Err("invalid Matrix owner link file".into());
    }
    let mut bytes = Vec::new();
    (&mut file).take(8193).read_to_end(&mut bytes).map_err(|_| "cannot read the Matrix owner link")?;
    let (bot, owner): (String, String) = serde_json::from_slice(&bytes).map_err(|_| "invalid Matrix owner link")?;
    if bot == owner || !crate::gateway::valid_user_id(&bot) || !crate::gateway::valid_user_id(&owner) {
        return Err("invalid Matrix IDs in owner link".into());
    }
    Ok(Some((bot, owner)))
}

pub fn matrix_owner(p: &Paths, account: &str) -> Option<String> {
    let (bot, owner) = matrix_link(p).ok()??;
    (bot == account).then_some(owner)
}

fn restore(p: &Paths, source: &Path) -> Result<()> {
    let destination = path(p);
    if destination.exists() {
        return Err("restore into an empty ezharness home, then switch profiles".into());
    }
    let copy = sql(Connection::open_with_flags(
        source,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    ))?;
    let version: i64 = sql(copy.pragma_query_value(None, "user_version", |r| r.get(0)))?;
    let integrity: String = sql(copy.pragma_query_value(None, "integrity_check", |r| r.get(0)))?;
    if version != 1
        || integrity != "ok"
        || sql(
            copy.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
                r.get::<_, i64>(0)
            }),
        )? != 0
    {
        return Err("backup schema or integrity check failed".into());
    }
    let temp = p.home.join(format!(".restore-{}", session::new_id()));
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(|e| e.to_string())?;
    let result = sql(copy.backup("main", &temp, None::<fn(rusqlite::backup::Progress)>))
        .and_then(|()| fs::hard_link(&temp, &destination).map_err(|e| e.to_string()));
    let _ = fs::remove_file(&temp);
    // What memory plugins kept refers to another archive: they start again.
    result.and_then(|()| share::note_forgotten_all(p))
}

fn export_legacy(p: &Paths, alias: &str, to: &Path) -> Result<()> {
    use std::io::Write;
    let (meta, msgs, _) = load(p, alias, OWNER)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)
        .map_err(|e| e.to_string())?;
    writeln!(
        output,
        "{}",
        serde_json::to_string(&meta).map_err(|e| e.to_string())?
    )
    .map_err(|e| e.to_string())?;
    for msg in msgs {
        writeln!(output, "{msg}").map_err(|e| e.to_string())?;
    }
    output.sync_all().map_err(|e| e.to_string())
}

fn reindex(p: &Paths) -> Result<String> {
    let mut db = open(p)?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    sql(tx.execute_batch(
        "INSERT INTO event_fts(event_fts) VALUES('rebuild');
         INSERT INTO claim_fts(claim_fts) VALUES('rebuild');
         DELETE FROM embeddings;"
    ))?;
    worker::unlearn(p, &tx)?;
    sql(tx.execute_batch(
        "INSERT INTO jobs(session,turn)
           SELECT DISTINCT e.session,e.turn FROM events e WHERE e.searchable!=''
             AND NOT EXISTS(SELECT 1 FROM suppression WHERE source=e.id)
           ON CONFLICT(session,turn) DO UPDATE SET available=0,lease=NULL,lease_until=0,attempt=0,error=NULL;"
    ))?;
    sql(tx.commit())?;
    wake(p);
    Ok("Rebuilt full-text search and queued every turn for embedding and extraction.".into())
}

pub fn named_project(p: &Paths, input: &str) -> Result<Option<i64>> {
    let db = open(p)?;
    let mut stmt = sql(db.prepare("SELECT id,alias FROM projects ORDER BY length(alias) DESC,id"))?;
    let aliases = sql(stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))))?;
    let input = input.to_lowercase();
    let mut matches = Vec::new();
    // Longest first: "ezharness-docs" covers the "ezharness" in it.
    let mut covered: Vec<(usize, usize)> = Vec::new();
    for alias in aliases {
        let (id, name) = sql(alias)?;
        let name = name.to_lowercase();
        if name.chars().count() < 3 {
            continue;
        }
        let found: Vec<(usize, usize)> = input
            .match_indices(&name)
            .map(|(i, _)| (i, i + name.len()))
            .filter(|&(i, end)| {
                !input[..i].chars().next_back().is_some_and(char::is_alphanumeric)
                    && !input[end..].chars().next().is_some_and(char::is_alphanumeric)
                    && !covered.iter().any(|&(a, b)| a <= i && end <= b)
            })
            .collect();
        if !found.is_empty() {
            matches.push(id);
            covered.extend(found);
        }
    }
    Ok(match matches.as_slice() {
        [id] => Some(*id),
        _ => None,
    })
}

/// What recall finds before a message, with what memory plugins add when a
/// request asks for `plugins`: their evidence, and more to report.
pub type ProbeRecall<'a> = dyn Fn(&crate::rt::Controls, &str, &dyn Fn() -> Result<String>) -> Result<(String, Option<Value>)> + 'a;

/// For benchmarks: a JSON request a line on stdin, and what recall shows for
/// each on stdout.
pub fn probe_with(p: &Paths, plugins: &ProbeRecall) -> Result<String> {
    use std::io::{BufRead, Write};
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let request: Value = decode(&line.map_err(|e| e.to_string())?)?;
        let query = request["query"].as_str().ok_or("probe query is required")?;
        let mode = match request["mode"].as_str() {
            Some("lexical") => recall::RecallMode::Lexical,
            Some("hybrid") => recall::RecallMode::Hybrid,
            Some("reranked") => recall::RecallMode::Reranked,
            _ => return Err("probe mode must be lexical, hybrid or reranked".into()),
        };
        let env = p.clone();
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        if let Some(alias) = request["project"].as_str() {
            let db = open(p)?;
            let id = sql(db
                .query_row("SELECT id FROM projects WHERE alias=?1", [alias], |r| {
                    r.get(0)
                })
                .optional())?
            .ok_or("probe project is unknown")?;
            *crate::rt::lock(&ctl.memory_project) = Some(id);
        }
        let native = || recall::recall_mode(&env, &ctl, query, mode, true);
        let (evidence, more) = if request["plugins"].as_bool() == Some(true) { plugins(&ctl, query, &native)? } else { (native()?, None) };
        let mut result = serde_json::json!({"evidence":evidence});
        for (k, v) in more.as_ref().and_then(Value::as_object).into_iter().flatten() {
            result[k] = v.clone();
        }
        if request["ranked"].as_bool() == Some(true) {
            result["ranked"] = serde_json::json!(recall::ranked(&env, &ctl, query, mode)?);
        }
        if request["answer"].as_bool() == Some(true) {
            // One that fails is one that's wrong. The others go on.
            result["answer"] = worker::answer(p, query, &evidence)
                .unwrap_or_else(|e| serde_json::json!({"text":format!("failed: {e}")}));
        }
        writeln!(out, "{result}")
            .and_then(|_| out.flush())
            .map_err(|e| e.to_string())?;
    }
    Ok(String::new())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) struct Home(PathBuf);
    impl Home {
        pub(crate) fn new() -> Self {
            Self(std::env::temp_dir().join(format!(
                "ezh-native-{}-{}",
                std::process::id(),
                session::new_id()
            )))
        }
        pub(crate) fn workspace(&self, dir: &str) -> Paths {
            fs::create_dir_all(self.0.join(dir)).unwrap();
            let p = Paths::new(self.0.join("home"), self.0.join(dir));
            p.ensure().unwrap();
            p
        }
    }
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn turn(p: &Paths, audience: &str, project: Option<i64>, text: &str) -> Meta {
        let mut meta = Meta::new("fixture");
        meta.audience = audience.into();
        meta.title = text.into();
        meta.turns = 1;
        let msg = json!({"role":"user","content":text});
        save(
            p,
            &meta,
            Some(std::slice::from_ref(&msg)),
            Save::Step {
                events: &[Event::new("user", msg.clone())],
                new_turn: true,
                project,
                from: Some(0),
                finished: Some(true),
            },
        )
        .unwrap();
        meta
    }

    #[test]
    fn owner_project_is_shared_across_interfaces_but_room_and_other_project_cannot_see_it() {
        let home = Home::new();
        let tty = home.workspace("project");
        let phone = home.workspace("phone");
        let other = home.workspace("other");
        let db = open(&tty).unwrap();
        let prj = project(&db, &tty).unwrap();
        let private = turn(&phone, OWNER, Some(prj), "Archive policy is PERSIST-273.");
        let room = room("matrix-account", "shared");
        turn(
            &phone,
            &room,
            Some(prj),
            "Archive policy is room-only PERSIST-991.",
        );
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        let hits = recall(&tty, &ctl, "PERSIST-273").unwrap();
        assert!(
            hits.contains("PERSIST-273") && !hits.contains("PERSIST-991"),
            "{hits}"
        );
        assert!(recall(&other, &ctl, "PERSIST-273").unwrap().is_empty());
        let reference = hits.split_whitespace().next().unwrap();
        assert!(
            evidence(&tty, OWNER, reference)
                .unwrap()
                .contains("PERSIST-273")
        );
        assert!(evidence(&phone, &room, reference).is_err());
        assert!(load(&phone, &private.id, &room).is_err());
        assert!(
            !list(&phone, &room)
                .unwrap()
                .iter()
                .any(|m| m.id == private.id)
        );
        let mut phone_ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        phone_ctl.remote = true;
        *crate::rt::lock(&phone_ctl.memory_project) = Some(prj);
        turn(
            &tty,
            OWNER,
            Some(prj),
            "Archive policy correction PERSIST-482.",
        );
        assert!(
            recall(&phone, &phone_ctl, "PERSIST-482")
                .unwrap()
                .contains("PERSIST-482")
        );

        let mut compacted = private.clone();
        compacted.summary = "Short summary".into();
        save(&phone, &compacted, Some(&[]), Save::Snapshot).unwrap();
        let (_, projection, _) = load(&phone, &private.id, OWNER).unwrap();
        assert!(projection.is_empty());
        assert!(
            archive(&phone, &private.id, OWNER).unwrap()[0]["content"]
                .as_str()
                .unwrap()
                .contains("PERSIST-273")
        );
        assert!(
            recall(&tty, &ctl, "PERSIST-273")
                .unwrap()
                .contains("PERSIST-273")
        );
    }

    #[test]
    fn a_correction_is_found_like_what_the_user_said() {
        let home = Home::new();
        let p = home.workspace("repo");
        let db = open(&p).unwrap();
        let prj = project(&db, &p).unwrap();
        let meta = turn(&p, OWNER, Some(prj), "Use the old retention value ALPHA-781.");
        let id = key(&db, &p, &meta.id).unwrap().unwrap();
        db.execute("INSERT INTO claims(session,turn,project,kind,subject,assertion,status,recorded,source,excerpt,version)
            SELECT session,turn,project,'decision','retention',searchable,'stated',recorded,id,searchable,'fixture'
            FROM events WHERE session=?1",[id]).unwrap();
        recall::correct(&p, "1", "Use the corrected retention value BETA-201.").unwrap();
        let found = search(&p, OWNER, "BETA-201", "", 8, recall::Span::default(), Order::Best).unwrap();
        assert!(found.contains("BETA-201"), "{found}");
        let page = session_page(&p, OWNER, Some(prj), Some(&meta.id), None, 20).unwrap().to_string();
        assert!(page.contains("BETA-201") && page.contains("\"user\""), "{page}");
    }

    #[test]
    fn a_longer_project_name_wins_over_the_one_in_it() {
        let home = Home::new();
        let mut ids = vec![];
        for dir in ["ezharness", "ezharness-docs"] {
            let p = home.workspace(dir);
            ids.push(project(&open(&p).unwrap(), &p).unwrap());
        }
        let p = home.workspace("ezharness");
        for (said, want) in [("fix the ezharness-docs page", Some(ids[1])), ("an ezharness-specific bug", Some(ids[0])),
            ("ezharness and ezharness-docs", None), ("what about ezharness?", Some(ids[0]))] {
            assert_eq!(named_project(&p, said).unwrap(), want, "{said}");
        }
    }

    #[test]
    fn imported_turns_are_indexed_and_reindexed() {
        let home = Home::new();
        let p = home.workspace("repo");
        let mut meta = Meta::new("legacy");
        meta.id = "old-one".into();
        meta.turns = 2;
        let lines = [serde_json::to_string(&meta).unwrap(), json!({"role":"user","content":"first"}).to_string(),
            json!({"role":"assistant","content":"one"}).to_string(), json!({"role":"user","content":"second"}).to_string()];
        fs::write(p.sessions().join("old-one.jsonl"), lines.join("\n") + "\n").unwrap();
        let id = import(&p, &meta.id, OWNER, None).unwrap();
        let db = open(&p).unwrap();
        let jobs = || db.query_row("SELECT count(*) FROM jobs WHERE session=?1", [id], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(jobs(), 2);
        db.execute("DELETE FROM jobs", []).unwrap();
        reindex(&p).unwrap();
        assert_eq!(jobs(), 2);
    }

    #[test]
    fn what_the_user_typed_last_skips_what_they_didnt() {
        let home = Home::new();
        let p = home.workspace("repo");
        let mut meta = Meta::new("fixture");
        meta.turns = 1;
        let said = |text: &str, typed: bool| json!({"role":"user","content":text,"typed":typed});
        let msgs = [said("one", true), said("two", true), said("from a job", false), said("from a hook", false)];
        let events: Vec<Event> = msgs.iter().map(|m| Event::new("user", m.clone())).collect();
        save(&p, &meta, Some(&msgs), Save::Step { events: &events, new_turn: true, project: None, from: Some(0), finished: Some(true) }).unwrap();
        let found: Vec<String> = typed(&p, &meta.id, 2).unwrap().into_iter().map(|t| t.said).collect();
        assert_eq!(found, ["one", "two"]);
        // On a program's task, only what they said since. It goes on after a restart, too.
        let mut add = |turn, kind: &str, text: &str| {
            meta.turns = turn;
            let (m, is_typed) = (said(text, kind == "user"), kind == "user");
            let events = [Event::new(kind, if is_typed { m.clone() } else { said(text, false) })];
            save(&p, &meta, Some(&[m]), Save::Step { events: &events, new_turn: true, project: None, from: Some(0), finished: Some(true) }).unwrap();
            typed(&p, &meta.id, 9).unwrap().into_iter().map(|t| t.said).collect::<Vec<_>>()
        };
        assert!(add(2, TOLD, "push it").is_empty());
        assert!(add(3, "resumed", "").is_empty());
        assert_eq!(add(4, "user", "three"), ["one", "two", "three"]);
    }

    #[test]
    fn legacy_collisions_backup_restore_and_deletion() {
        let home = Home::new();
        let a = home.workspace("a");
        let b = home.workspace("b");
        let mut meta = Meta::new("legacy");
        meta.id = "same-id".into();
        meta.turns = 1;
        for (paths, term) in [(&a, "alpha-281"), (&b, "beta-619")] {
            let content = format!(
                "{}\n{}\n",
                serde_json::to_string(&meta).unwrap(),
                json!({"role":"user","content":term})
            );
            fs::write(paths.sessions().join("same-id.jsonl"), content).unwrap();
        }
        let first = import(&a, &meta.id, OWNER, None).unwrap();
        let second = import(&b, &meta.id, OWNER, None).unwrap();
        assert_ne!(first, second);
        assert_eq!(import(&a, &meta.id, OWNER, None).unwrap(), first);
        let backup_file = home.0.join("backup.db");
        backup(&a, &backup_file).unwrap();
        let restored = Paths::new(home.0.join("restored"), a.root.clone());
        restored.ensure().unwrap();
        restore(&restored, &backup_file).unwrap();
        assert_eq!(
            projection(&open(&restored).unwrap(), first).unwrap()[0]["content"],
            "alpha-281"
        );
        export_legacy(&a, &meta.id, &home.0.join("legacy-snapshot.jsonl")).unwrap();
        assert!(
            fs::read_to_string(home.0.join("legacy-snapshot.jsonl"))
                .unwrap()
                .contains("alpha-281")
        );
        delete_session(&a, &meta.id).unwrap();
        assert!(
            import(&a, &meta.id, OWNER, None)
                .unwrap_err()
                .contains("deleted")
        );
        assert!(evidence(&a, OWNER, &format!("{first}#1")).is_err());
        assert!(
            evidence(&b, OWNER, &format!("{second}#1"))
                .unwrap()
                .contains("beta-619")
        );
    }

    #[test]
    fn correction_and_forget_survive_reindex() {
        let home = Home::new();
        let p = home.workspace("repo");
        let db = open(&p).unwrap();
        let prj = project(&db, &p).unwrap();
        let meta = turn(
            &p,
            OWNER,
            Some(prj),
            "Use the old retention value ALPHA-781.",
        );
        let id = key(&db, &p, &meta.id).unwrap().unwrap();
        db.execute("INSERT INTO claims(session,turn,project,kind,subject,assertion,status,recorded,source,excerpt,version)
            SELECT session,turn,project,'decision','retention',searchable,'stated',recorded,id,searchable,'fixture'
            FROM events WHERE session=?1",[id]).unwrap();
        recall::correct(&p, "1", "Use the corrected retention value BETA-201.").unwrap();
        assert!(inspect_for_test(&p, "2").contains("BETA-201"));
        forget_for_test(&p, "2");
        reindex(&p).unwrap();
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        assert!(!recall(&p, &ctl, "BETA-201").unwrap().contains("BETA-201"));
        let original: String = recall::inspect(&p, "1").unwrap();
        assert!(original.contains("ALPHA-781"));
        assert!(recall::claims_for_test(&p, "retention").is_empty());
    }

    #[test]
    fn older_sessions_that_may_be_from_a_chat_wait_for_the_owner() {
        let home = Home::new();
        let p = home.workspace("general");
        for id in ["twice", "rotated"] {
            let mut meta = Meta::new("legacy");
            meta.id = id.into();
            meta.turns = 1;
            let text = json!({"role":"user","content":format!("We decided on CHAT-{id}.")});
            fs::write(
                p.sessions().join(format!("{id}.jsonl")),
                format!("{}\n{text}\n", serde_json::to_string(&meta).unwrap()),
            )
            .unwrap();
        }
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        // Two rooms point at one session, one session has no room, and then
        // the map can't be read at all.
        for chats in [r#"{"!a:x":"twice","!b:x":"twice"}"#, "{broken"] {
            fs::write(p.sessions().join("chats.json"), chats).unwrap();
            assert!(session::list(&p).is_empty(), "{chats}");
            assert_eq!(recall(&p, &ctl, "CHAT decided").unwrap(), "");
        }
        let report = maintenance(&p, &["import".into()], false).unwrap();
        assert!(report.contains("twice") && report.contains("rotated"), "{report}");
        maintenance(&p, &["import".into(), "rotated".into()], false).unwrap();
        assert_eq!(session::list(&p).len(), 1);
        // One that the chat itself went on with is the chat's, until they say so.
        fs::write(p.sessions().join("chats.json"), r#"{"!a:x":"twice"}"#).unwrap();
        let chat = room("@bot:x", "!a:x");
        session::load_scoped(&p, "twice", &chat, Some("!a:x")).unwrap();
        assert!(!recall(&p, &ctl, "CHAT decided").unwrap().contains("CHAT-twice"));
        assert!(maintenance(&p, &["import".into()], false).unwrap().contains("twice: belongs to a chat"));
        maintenance(&p, &["import".into(), "twice".into()], false).unwrap();
        assert!(recall(&p, &ctl, "CHAT decided").unwrap().contains("CHAT-twice"));
        assert!(session::load_scoped(&p, "twice", &chat, Some("!a:x")).is_err());
        // An older ezharness went on with it.
        let file = p.sessions().join("rotated.jsonl");
        let more = fs::read_to_string(&file).unwrap() + "{\"role\":\"user\",\"content\":\"more\"}\n";
        fs::write(&file, more).unwrap();
        let report = maintenance(&p, &["import".into()], false).unwrap();
        assert!(report.contains("rotated: changed"), "{report}");
    }

    /// A session with one turn. Returns its ID and its key in references.
    pub(crate) fn exchange(p: &Paths, prj: i64, said: &str, reply: &str) -> (String, i64) {
        let mut meta = Meta::new("fixture");
        meta.title = said.into();
        meta.turns = 1;
        let msgs = [
            json!({"role":"user","content":said}),
            json!({"role":"assistant","content":reply}),
        ];
        save(
            p,
            &meta,
            Some(&msgs),
            Save::Step {
                events: &[
                    Event::new("user", msgs[0].clone()),
                    Event::new("assistant", msgs[1].clone()),
                ],
                new_turn: true,
                project: Some(prj),
                from: Some(0),
                finished: Some(true),
            },
        )
        .unwrap();
        let id = key(&open(p).unwrap(), p, &meta.id).unwrap().unwrap();
        (meta.id, id)
    }

    /// What the worker would have learned from the first event of a session.
    fn learn(p: &Paths, session: i64, subject: &str, assertion: &str) -> i64 {
        let db = open(p).unwrap();
        db.execute(
            "INSERT INTO claims(session,turn,project,kind,subject,assertion,status,recorded,source,excerpt,version)
             SELECT session,turn,project,'decision',?2,?3,'stated',recorded,id,searchable,'fixture'
             FROM events WHERE session=?1 AND seq=1",
            params![session, subject, assertion],
        )
        .unwrap();
        db.last_insert_rowid()
    }

    #[test]
    fn evidence_can_be_forgotten_without_models() {
        let home = Home::new();
        let p = home.workspace("repo");
        let prj = project(&open(&p).unwrap(), &p).unwrap();
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        let said = "My locker code is LOCKER-4417.";
        let (_, a) = exchange(&p, prj, said, "Noted.");
        // Said again, repeated by the agent, and cited in a later answer.
        exchange(&p, prj, said, "Sure. My locker code is LOCKER-4417, you said.");
        exchange(&p, prj, "What was it again?", &format!("It's LOCKER-4417 ({a}#1)."));
        let (_, other) = exchange(&p, prj, "The spare LOCKER-4417 key hangs in the kitchen.", "Good to know.");
        // Each item is a message, with the other side of its exchange indented under it.
        let items = |s: &str| s.lines().filter(|l| !l.starts_with(' ')).count();
        let before = recall(&p, &ctl, "LOCKER-4417").unwrap();
        assert_eq!(before.matches("LOCKER-4417").count(), 4, "{before}");

        let report = recall::forget(&p, &format!("{a}#1")).unwrap();
        reindex(&p).unwrap();
        let left = recall(&p, &ctl, "LOCKER-4417").unwrap();
        assert!(items(&left) == 1 && left.contains("kitchen"), "{left}");
        assert_eq!(left.matches("LOCKER-4417").count(), 1, "not under another either: {left}");
        assert!(report.contains(&format!("{other}#1")), "what differs is mentioned: {report}");
        // Reading on from a neighbour doesn't show it. Asking for it does.
        assert!(!evidence(&p, OWNER, &format!("{a}#2")).unwrap().contains("LOCKER-4417"));
        assert!(evidence(&p, OWNER, &format!("{a}#1")).unwrap().contains("LOCKER-4417"));
        assert!(recall::forget(&p, "999#1").is_err());
    }

    #[test]
    fn a_found_message_comes_with_the_other_side_of_its_exchange() {
        let home = Home::new();
        let p = home.workspace("repo");
        let prj = project(&open(&p).unwrap(), &p).unwrap();
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        // Only the question has the words. The answer is in the reply.
        let (_, s) = exchange(&p, prj, "Which port does the staging proxy use?", "It listens on 8443.");
        let found = recall(&p, &ctl, "staging proxy port").unwrap();
        assert!(found.starts_with(&format!("{s}#1 ")) && found.contains(&format!("\n  {s}#2 [assistant] \"It listens on 8443.\"")), "{found}");
        recall::forget(&p, &format!("{s}#2")).unwrap();
        reindex(&p).unwrap();
        let found = recall(&p, &ctl, "staging proxy port").unwrap();
        assert!(found.contains("staging proxy") && !found.contains("8443"), "{found}");
    }

    #[test]
    fn a_question_about_many_things_sees_as_much_as_any() {
        let home = Home::new();
        let p = home.workspace("repo");
        let prj = project(&open(&p).unwrap(), &p).unwrap();
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        let plants = ["fern", "cactus", "orchid", "basil", "ivy", "aloe", "palm", "mint", "jade", "sage", "lily", "moss"];
        for plant in plants {
            exchange(&p, prj, &format!("I bought a {plant} plant at the market today."), "Nice!");
        }
        let seen = |query| plants.iter().filter(|plant| recall(&p, &ctl, query).unwrap().contains(&format!("a {plant} plant"))).count();
        assert_eq!(seen("plant I bought at the market"), 8);
        // More, shorter, made answers worse.
        assert_eq!(seen("How many plants did I buy at the market?"), 8);
    }

    #[test]
    fn a_compaction_summary_is_found_like_a_message() {
        let home = Home::new();
        let p = home.workspace("repo");
        let prj = project(&open(&p).unwrap(), &p).unwrap();
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        let (alias, _) = exchange(&p, prj, "Let's set up the build.", "Sure.");
        let (mut meta, msgs, _) = load(&p, &alias, OWNER).unwrap();
        meta.summary = "We moved the build to Bun; tests stay on Node because of the mocks (BUILD-731).".into();
        save(&p, &meta, Some(&msgs), Save::State).unwrap();
        save(&p, &meta, Some(&msgs), Save::State).unwrap();
        let db = open(&p).unwrap();
        let count = || -> i64 { db.query_row("SELECT count(*) FROM events WHERE kind='summary'", [], |r| r.get(0)).unwrap() };
        assert_eq!(count(), 1, "once for each summary");
        let found = search(&p, OWNER, "BUILD-731 mocks", "", 8, Span::default(), Order::Best).unwrap();
        assert!(found.contains("[summary;") && found.contains("BUILD-731"), "{found}");
        let recalled = recall(&p, &ctl, "why do tests stay on Node BUILD-731").unwrap();
        let lines: Vec<&str> = recalled.lines().collect();
        let at = lines.iter().position(|l| l.contains("[summary;")).expect("recalled");
        assert!(lines.get(at + 1).is_none_or(|next| !next.starts_with("  ")), "on its own: {recalled}");
        // Not as if the assistant had said it.
        assert!(!archive(&p, &alias, OWNER).unwrap().iter().any(|m| m.to_string().contains("BUILD-731")));
        meta.summary.push_str(" Later: CI caches node_modules.");
        save(&p, &meta, Some(&msgs), Save::State).unwrap();
        assert_eq!(count(), 2, "a new one, dated");
    }

    #[test]
    fn a_search_keeps_to_its_dates_and_order() {
        let home = Home::new();
        let p = home.workspace("repo");
        let db = open(&p).unwrap();
        let prj = project(&db, &p).unwrap();
        let day = |d: &str| Span::parse(Some(d), None).unwrap().from.unwrap();
        for (date, said) in [("2026-03-02", "The deploy script failed on the first try."), ("2026-03-20", "The deploy script failed again after the upgrade."), ("2026-04-11", "The deploy script failed once more in April.")] {
            let (_, session) = exchange(&p, prj, said, "Noted.");
            assert_eq!(db.execute("UPDATE events SET recorded=?1 WHERE session=?2", params![day(date) + 3600, session]).unwrap(), 2);
        }
        let found = |span, order| search(&p, OWNER, "deploy script failed", "", 8, span, order).unwrap();
        let march = found(Span::parse(Some("2026-03-01"), Some("2026-03-31")).unwrap(), Order::Oldest);
        assert!(march.contains("first try") && march.contains("after the upgrade") && !march.contains("April"), "{march}");
        assert!(march.find("first try") < march.find("after the upgrade"), "oldest first: {march}");
        let newest = found(Span::default(), Order::Newest);
        assert!(newest.find("April") < newest.find("after the upgrade") && newest.find("after the upgrade") < newest.find("first try"), "{newest}");
        assert!(newest.contains("; 2026-04-11") || newest.contains("Apr"), "with its date: {newest}");
        assert!(Span::parse(Some("2026-02-30"), None).is_err() && Span::parse(Some("March"), None).is_err());
    }

    #[test]
    fn searches_survive_odd_queries() {
        let home = Home::new();
        let p = home.workspace("repo");
        let prj = project(&open(&p).unwrap(), &p).unwrap();
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        for text in [
            "The build stops with E0425 in src/llm.rs when I pass --resume.",
            "Simpan sandaran selama tiga puluh hari.",
            "Das Müll-Archiv läuft über Nacht.",
            "We replaced the parser because it dropped quotes.",
        ] {
            exchange(&p, prj, text, "OK.");
        }
        for (query, want) in [
            ("what about src/llm.rs?", "E0425"),
            ("e0425", "E0425"),
            ("does --resume work now", "E0425"),
            ("berapa lama simpan sandaran?", "tiga puluh"),
            ("MÜLL-ARCHIV", "Nacht"),
            ("what was the replacement about?", "parser"),
            ("parser\" AND (NEAR * quotes:", "parser"),
        ] {
            let found = recall(&p, &ctl, query).unwrap();
            assert!(found.lines().next().is_some_and(|l| l.contains(want)), "{query}: {found}");
        }
        for query in ["", "\"", "NEAR(", "* ^ :", "😀", "the of and", "İ", "\u{0}"] {
            recall(&p, &ctl, query).unwrap();
            search(&p, OWNER, query, "", 5, Span::default(), Order::Best).unwrap();
        }
    }

    #[test]
    fn a_question_after_a_long_paste_is_still_searched_for() {
        let home = Home::new();
        let p = home.workspace("repo");
        let prj = project(&open(&p).unwrap(), &p).unwrap();
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        exchange(&p, prj, "For staging we picked port 8443 on the gateway box.", "OK.");
        for n in 0..40 {
            exchange(&p, prj, &format!("Worker {n} restarted after the queue drained."), "OK.");
        }
        let trace: Vec<String> = (0..30).map(|n| format!("frame{n} at module{n}::handler{n} (file{n}.rs)")).collect();
        let query = format!("{}\nWhat port did we pick for staging?", trace.join("\n"));
        let found = recall(&p, &ctl, &query).unwrap();
        assert!(found.contains("8443"), "{found}");
        let searched = search(&p, OWNER, &query, "", 5, Span::default(), Order::Best).unwrap();
        assert!(searched.contains("8443"), "{searched}");
    }

    #[test]
    fn a_name_written_as_one_word_comes_first() {
        let home = Home::new();
        let p = home.workspace("repo");
        let prj = project(&open(&p).unwrap(), &p).unwrap();
        exchange(&p, prj, "Pre release builds: commit first, commit often, and tag the pre release.", "OK.");
        exchange(&p, prj, "The pre-commit hook runs the linter.", "OK.");
        let searched = search(&p, OWNER, "what does pre-commit do", "", 5, Span::default(), Order::Best).unwrap();
        let first = searched.lines().find(|l| l.starts_with("  ")).unwrap_or("");
        assert!(first.contains("pre-commit"), "{searched}");
    }

    #[test]
    fn revision_window_limits_claims_and_references() {
        let home = Home::new();
        let p = home.workspace("repo");
        let db = open(&p).unwrap();
        let prj = project(&db, &p).unwrap();
        for (n, word) in ["seven", "fourteen", "thirty"].iter().enumerate() {
            let (_, id) = exchange(&p, prj, &format!("Keep {word} days."), "OK.");
            learn(&p, id, "retention", word);
            let date = format!("2026-03-{:02}", [1,10,20][n]);
            let time = Span::parse(Some(&date), None).unwrap().from.unwrap();
            db.execute("UPDATE claims SET recorded=?1 WHERE session=?2", [time,id]).unwrap();
            db.execute("UPDATE events SET recorded=?1 WHERE session=?2", [time,id]).unwrap();
        }
        db.execute_batch("INSERT INTO relations VALUES(2,1,'supersedes'),(3,2,'supersedes')").unwrap();
        let span = Span::parse(Some("2026-03-05"), Some("2026-03-12")).unwrap();
        let shown = search(&p, OWNER, "retention", "", 5, span, Order::Best).unwrap();
        assert!(shown.contains("fourteen") && !shown.contains("seven") && !shown.contains("thirty") && !shown.contains("newer:"), "{shown}");
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        let shown = recall(&p, &ctl, "retention as of 2026-03-12").unwrap();
        assert!(shown.find("fourteen").unwrap() < shown.find("seven").unwrap() && !shown.contains("thirty"), "{shown}");
        db.execute("UPDATE events SET recorded=2000000000 WHERE seq=2", []).unwrap();
        let shown = recall(&p, &ctl, "Keep as of 2026-03-12").unwrap();
        assert!(shown.contains("fourteen") && !shown.contains("OK."), "{shown}");
    }

    #[test]
    fn revision_chain_follows_only_visible_decisions() {
        let home = Home::new();
        let p = home.workspace("repo");
        let db = open(&p).unwrap();
        let prj = project(&db, &p).unwrap();
        for word in ["seven", "fourteen", "thirty", "private"] {
            let (_, id) = exchange(&p, prj, &format!("Keep {word} days."), "OK.");
            learn(&p, id, word, word);
        }
        db.execute_batch("UPDATE sessions SET audience='room' WHERE id=4;
            INSERT INTO relations VALUES(2,1,'supersedes'),(3,2,'supersedes'),(4,3,'supersedes')").unwrap();
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        let shown = recall(&p, &ctl, "seven").unwrap();
        assert!(shown.lines().next().unwrap().contains("thirty") && shown.contains("newer: 3#1") && shown.contains("fourteen"), "{shown}");
        let searched = search(&p, OWNER, "seven", "", 5, Span::default(), Order::Best).unwrap();
        assert!(searched.matches("Keep seven").count() == 1 && searched.find("thirty") < searched.find("seven"), "{searched}");
        db.execute_batch("INSERT INTO relations VALUES(1,3,'supersedes')").unwrap();
        let shown = recall(&p, &ctl, "thirty").unwrap();
        assert!(!shown.contains("4#1") && !shown.contains("private") && shown.matches("Keep thirty").count()==1, "{shown}");
    }

    #[test]
    fn displayed_passages_favour_the_answer_and_identifier() {
        let home = Home::new();
        let p = home.workspace("repo");
        let prj = project(&open(&p).unwrap(), &p).unwrap();
        let gap = "İ界 ".repeat(200);
        let text = format!("Deployment {gap} deployment port 8443 {gap} src/deploy.rs");
        exchange(&p, prj, &text, "OK.");
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        for (query, answer) in [("deployment port", "8443"), ("deployment port src/deploy.rs", "src/deploy.rs")] {
            let found = recall(&p, &ctl, query).unwrap();
            let searched = search(&p, OWNER, query, "", 5, Span::default(), Order::Best).unwrap();
            assert!(found.contains(answer) && searched.contains(answer), "{found} {searched}");
        }
    }

    #[test]
    fn what_was_learned_is_shown_in_the_users_own_words() {
        let home = Home::new();
        let p = home.workspace("repo");
        let prj = project(&open(&p).unwrap(), &p).unwrap();
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        let (_, a) = exchange(&p, prj, "Approve seven days for now, it's tracked as ARC-9.", "OK.");
        let (_, b) = exchange(&p, prj, "Make it thirty days, support needs the cycle.", "OK.");
        let first = learn(&p, a, "backup retention", "Backups stay seven days.");
        let second = learn(&p, b, "backup retention", "Backups stay thirty days.");
        open(&p).unwrap().execute("INSERT INTO relations VALUES(?1,?2,'supersedes')", [second, first]).unwrap();
        // Neither message says "backup retention".
        let found = recall(&p, &ctl, "backup retention").unwrap();
        assert!(found.contains("tracked as ARC-9") && found.contains("support needs the cycle"), "{found}");
        assert!(found.contains(&format!("newer: {b}#1")) && !found.contains("superseded"), "{found}");
        // The agent's own search says the same.
        let searched = search(&p, OWNER, "seven days", "", 5, Span::default(), Order::Best).unwrap();
        assert!(searched.lines().any(|l| l.starts_with("• session") && l.contains(&format!("newer: {b}#1"))), "{searched}");
        let searched = search(&p, OWNER, "backup retention", "", 5, Span::default(), Order::Best).unwrap();
        assert!(searched.contains("Learned from what the user said") && searched.contains("tracked as ARC-9"), "{searched}");

        let other = home.workspace("other");
        let theirs = project(&open(&other).unwrap(), &other).unwrap();
        let (_, c) = exchange(&other, theirs, "Client SECRET-4 wants it, but I prefer short answers.", "OK.");
        let id = learn(&other, c, "answers", "The user prefers short answers.");
        open(&p).unwrap().execute("UPDATE claims SET kind='preference',project=NULL WHERE id=?1", [id]).unwrap();
        let found = recall(&p, &ctl, "how should answers be").unwrap();
        assert!(found.contains("prefers short answers") && !found.contains("SECRET-4"), "{found}");
        // What was corrected isn't shown as it was.
        recall::correct(&p, &format!("{a}#1"), "Backups stay seven days, tracked as ARC-10.").unwrap();
        let found = recall(&p, &ctl, "backups tracked seven days").unwrap();
        assert!(found.contains("ARC-10") && !found.contains("ARC-9"), "{found}");
    }

    #[test]
    fn what_is_not_about_a_project_comes_up_everywhere() {
        let home = Home::new();
        let (shop, blog, phone) = (home.workspace("shop"), home.workspace("blog"), home.workspace("phone"));
        let db = open(&shop).unwrap();
        let ids = [project(&db, &shop).unwrap(), project(&db, &blog).unwrap()];
        turn(&shop, OWNER, Some(ids[0]), "The shop deploys on Fridays.");
        turn(&blog, OWNER, Some(ids[1]), "The blog deploys on Mondays.");
        // Said on the phone, with no project selected, and learned as a fact.
        let mut ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        ctl.remote = true;
        assert_eq!(active_project(&phone, &ctl).unwrap(), None);
        turn(&phone, OWNER, None, "My yoga class is at Riverside hall.");
        let session: i64 = db.query_row("SELECT max(id) FROM sessions", [], |r| r.get(0)).unwrap();
        db.execute("INSERT INTO claims(session,turn,project,kind,subject,assertion,status,recorded,source,excerpt,version)
            SELECT session,turn,NULL,'fact','weekly exercise','Weekly exercise happens at Riverside.','stated',1,id,searchable,'t' FROM events WHERE session=?1", [session]).unwrap();
        let room = room("@bot:x", "!a:x");
        turn(&phone, &room, None, "A guest deploys on Sundays.");

        // A project has its own, and what isn't about any. The fact is found by its own words.
        let tty = crate::rt::Controls::new(crate::config::Mode::Plan);
        for query in ["yoga", "weekly exercise"] {
            assert!(recall(&shop, &tty, query).unwrap().contains("Riverside hall"), "{query}");
        }
        let found = recall(&shop, &tty, "deploys").unwrap();
        assert!(found.contains("Fridays") && !found.contains("Mondays") && !found.contains("Sundays"), "{found}");
        // With none selected, it's all of them, and it says which.
        let found = recall(&phone, &ctl, "deploys").unwrap();
        assert!(found.contains("project shop] \"The shop") && found.contains("project blog] \"The blog") && !found.contains("Sundays"), "{found}");
        assert!(recall(&phone, &ctl, "weekly exercise").unwrap().contains("Riverside hall"));
        // A guest only has the guest's.
        *crate::rt::lock(&ctl.audience) = room;
        let found = recall(&phone, &ctl, "deploys yoga weekly exercise").unwrap();
        assert!(found.contains("Sundays") && !found.contains("project") && !found.contains("Fridays") && !found.contains("Riverside"), "{found}");

        assert!(select_project(&phone, "dm:x", Some("shop")).unwrap().is_some());
        assert!(status(&phone, Some("dm:x"), false).unwrap().contains("2 sessions · 1 learned claims"));
        assert_eq!(select_project(&phone, "dm:x", Some("all")).unwrap(), None);
        assert!(status(&phone, Some("dm:x"), false).unwrap().contains("3 sessions"));
        fs::write(shop.sessions().join("old.jsonl"), "{}").unwrap();
        assert!(status(&shop, None, false).unwrap().contains("1 older session file not imported"));
    }

    #[test]
    fn forgetting_a_fact_forgets_its_duplicates() {
        let home = Home::new();
        let p = home.workspace("repo");
        let prj = project(&open(&p).unwrap(), &p).unwrap();
        let (_, a) = exchange(&p, prj, "We deploy on Fridays.", "Fine.");
        let (_, b) = exchange(&p, prj, "Remember, deploys happen each Friday!", "Yes.");
        let first = learn(&p, a, "deploy day", "Deploys happen on Fridays.");
        learn(&p, b, "deployment schedule", "deploys happen on fridays");
        recall::forget(&p, &first.to_string()).unwrap();
        assert_eq!(recall::claims_for_test(&p, "deploys fridays"), "");
    }

    #[test]
    fn forgetting_a_change_does_not_bring_back_what_it_replaced() {
        let home = Home::new();
        let p = home.workspace("repo");
        let prj = project(&open(&p).unwrap(), &p).unwrap();
        for value in ["ALPHA", "BETA", "GAMMA"] {
            let (_, id) = exchange(&p, prj, &format!("Use retention {value} instead."), "OK.");
            learn(&p, id, "retention", &format!("Retention is {value}."));
        }
        open(&p).unwrap().execute_batch("INSERT INTO relations VALUES(2,1,'supersedes'),(3,2,'supersedes');").unwrap();
        for gone in ["2", "3"] {
            recall::forget(&p, gone).unwrap();
            let left = recall::claims_for_test(&p, "retention");
            let old = left.lines().find(|l| l.contains("ALPHA")).unwrap_or_default();
            assert!(old.contains("superseded"), "after {gone}: {left}");
        }
    }

    #[test]
    fn deleting_a_session_hides_answers_that_cite_it() {
        let home = Home::new();
        let p = home.workspace("repo");
        let prj = project(&open(&p).unwrap(), &p).unwrap();
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        let (alias, a) = exchange(&p, prj, "The vault is at VAULT-82, word marzipan.", "Noted.");
        exchange(&p, prj, "Where is it?", &format!("At VAULT-82 [{a}#1]."));
        let legacy = p.sessions().join(format!("{alias}.jsonl"));
        fs::write(&legacy, "an old copy").unwrap();
        let report = delete_session(&p, &alias).unwrap();
        assert!(report.contains(&legacy.display().to_string()), "{report}");
        assert_eq!(recall(&p, &ctl, "VAULT-82").unwrap(), "");
        for file in ["memory.sqlite3", "memory.sqlite3-wal"] {
            let bytes = fs::read(p.home.join(file)).unwrap_or_default();
            let left = bytes.windows(8).any(|w| w.eq_ignore_ascii_case(b"marzipan"));
            assert!(!left, "deleted words are still in {file}");
        }
    }

    fn inspect_for_test(p: &Paths, id: &str) -> String {
        recall::inspect(p, id).unwrap()
    }
    fn forget_for_test(p: &Paths, id: &str) {
        recall::forget(p, id).unwrap();
    }
}
