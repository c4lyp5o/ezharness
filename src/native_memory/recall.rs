use super::*;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

#[derive(Clone)]
pub(super) struct Hit {
    pub event: i64,
    session: i64,
    seq: i64,
    turn: i64,
    kind: String,
    recorded: u64,
    text: String,
    passage: Option<usize>,
}

impl Hit {
    fn reference(&self) -> String {
        format!("{}#{}", self.session, self.seq)
    }
}

/// Words that say nothing about the topic.
const COMMON: &[&str] = &[
    "a", "about", "after", "all", "am", "an", "and", "any", "are", "as", "at", "be", "been", "before", "but", "by", "can", "could",
    "did", "do", "does", "doing", "done", "for", "from", "get", "got", "had", "has", "have", "he", "her", "his", "how", "if", "in",
    "into", "is", "it", "its", "just", "let", "me", "my", "no", "not", "of", "on", "or", "our", "please", "she", "should", "so",
    "some", "that", "the", "their", "them", "then", "there", "they", "this", "to", "up", "us", "was", "we", "were", "what", "when",
    "where", "which", "who", "why", "will", "with", "would", "you", "your",
];

pub fn terms(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut all: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|v| v.chars().count() >= 2 && v.len() <= 128)
        .map(str::to_lowercase)
        .filter(|v| !COMMON.contains(&v.as_str()))
        .filter(|v| seen.insert(v.clone()))
        .collect();
    // A pasted log or trace with the question at the end: keep both ends.
    if all.len() > 24 {
        all.drain(12..all.len() - 12);
    }
    all
}

/// The words to match, each quoted, and each name written as one word
/// (`recall_mode`, `pre-commit`, `src/llm.rs`) also as a phrase, so the
/// messages that have it as written come first.
fn fts_query(query: &str) -> String {
    let mut clauses: Vec<String> = terms(query).into_iter().map(|v| format!("\"{v}\"")).collect();
    let mut seen = HashSet::new();
    for word in query.split_whitespace() {
        let word = word.trim_matches(|c: char| !c.is_alphanumeric());
        let parts: Vec<String> = word.split(|c: char| !c.is_alphanumeric()).filter(|p| !p.is_empty()).map(str::to_lowercase).collect();
        if parts.len() >= 2 && parts.len() <= 6 && seen.insert(parts.clone()) {
            clauses.push(format!("\"{}\"", parts.join(" ")));
        }
    }
    clauses.join(" OR ")
}

/// The dates that constrain automatic recall, including plugin citations.
pub fn recall_dates(query: &str) -> (Option<i64>, Option<i64>) {
    let (_, span) = recall_query(query, crate::prompt::today());
    (span.from, span.to)
}

/// A day the query names, and whether it starts the period (since, after)
/// or ends it (as of, before, on).
fn named_day(query: &str) -> Option<(bool, i64)> {
    static EVENT_TIME: OnceLock<regex::Regex> = OnceLock::new();
    if EVENT_TIME.get_or_init(|| regex::Regex::new(
        r"(?i)^\s*(?:when|(?:on )?what date|how long ago) (?:did|was|were|has|had)\b",
    ).expect("static event date pattern")).is_match(query) {
        return None;
    }
    static DATE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let matched = DATE
        .get_or_init(|| {
            regex::Regex::new(
        r"(?i)\b(as of|before|on|since|after)\s+(?:(\d{4})-(\d{2})-(\d{2})|([a-z]+)\s+(\d{1,2}),?\s+(\d{4}))"
    ).expect("static date pattern")
        })
        .captures(query)?;
    let number = |n| matched.get(n).and_then(|x| x.as_str().parse::<i32>().ok());
    let (year, month, day) = if let Some(year) = number(2) {
        (year, number(3)?, number(4)?)
    } else {
        let month = matched.get(5)?.as_str().to_lowercase();
        let names = [
            "january",
            "february",
            "march",
            "april",
            "may",
            "june",
            "july",
            "august",
            "september",
            "october",
            "november",
            "december",
        ];
        let month = names.iter().position(|v| v == &month)? as i32 + 1;
        (number(7)?, month, number(6)?)
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // SAFETY: libc::tm is a plain C struct. mktime normalizes local calendar time.
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    local.tm_year = year - 1900;
    local.tm_mon = month - 1;
    local.tm_mday = day;
    local.tm_isdst = -1;
    let word = matched[1].to_ascii_lowercase();
    let lower = word == "since" || word == "after";
    // Before a day and since it start at its first second; the rest at its last.
    if word != "before" && word != "since" {
        local.tm_hour = 23;
        local.tm_min = 59;
        local.tm_sec = 59;
    }
    let time = unsafe { crate::os::mktime(&mut local) };
    if time < 0 || local.tm_mday != day || local.tm_mon != month - 1 {
        None
    } else {
        Some((lower, time - i64::from(word == "before") + i64::from(word == "after")))
    }
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Hit> {
    Ok(Hit {
        event: r.get(0)?,
        session: r.get(1)?,
        seq: r.get(2)?,
        kind: r.get(3)?,
        recorded: r.get::<_, i64>(4)? as u64,
        text: r.get(5)?,
        turn: r.get(6)?,
        passage: None,
    })
}

fn lexical(
    db: &Connection,
    audience: &str,
    project: Option<i64>,
    exclude: Option<i64>,
    query: &str,
    limit: usize,
    span: Span,
) -> Result<Vec<Hit>> {
    let deliberate = span.tools;
    let query = fts_query(query);
    if query.is_empty() {
        return Ok(vec![]);
    }
    if span.assistant {
        return lexical_replies(db, audience, project, exclude, &query, limit, span);
    }
    let mut stmt = sql(db.prepare(
        "SELECT e.id,e.session,e.seq,CASE WHEN s.audience='owner' OR e.actor IS NULL THEN e.kind ELSE e.kind||' '||e.actor END,e.recorded,e.searchable,e.turn FROM event_fts
         JOIN events e ON e.id=event_fts.rowid JOIN sessions s ON s.id=e.session
         WHERE event_fts MATCH ?1 AND s.audience=?2 AND (?3 IS NULL OR e.project IS NULL OR e.project=?3)
         AND (?4 IS NULL OR e.session!=?4) AND (?6 IS NULL OR e.recorded BETWEEN 1 AND ?6)
         AND NOT EXISTS(SELECT 1 FROM suppression WHERE source=e.id)
         AND (?7 OR e.kind NOT IN ('tool-text','legacy-tool')) AND (?8 IS NULL OR e.recorded>=?8)
         ORDER BY bm25(event_fts), e.id DESC LIMIT ?5",
    ))?;
    sql(sql(stmt.query_map(
        params![query, audience, project, exclude, limit as i64, span.to, deliberate, span.from],
        row,
    ))?
    .collect())
}

/// A query can match the text of an answer or the question it answered.
fn lexical_replies(
    db: &Connection, audience: &str, project: Option<i64>, exclude: Option<i64>,
    query: &str, limit: usize, span: Span,
) -> Result<Vec<Hit>> {
    let mut stmt = sql(db.prepare(
        "WITH matches AS MATERIALIZED (
            SELECT e.id,e.session,e.turn,e.seq,e.kind,bm25(event_fts) AS score FROM event_fts
            JOIN events e ON e.id=event_fts.rowid JOIN sessions s ON s.id=e.session
            WHERE event_fts MATCH ?1 AND s.audience=?2 AND (?3 IS NULL OR e.project IS NULL OR e.project=?3)
            AND (?4 IS NULL OR e.session!=?4) AND (?6 IS NULL OR e.recorded>=?6)
            AND (?7 IS NULL OR e.recorded BETWEEN 1 AND ?7)
            AND e.kind IN ('user','legacy-user','assistant','legacy-assistant')
            AND NOT EXISTS(SELECT 1 FROM suppression WHERE source=e.id)
            ORDER BY score,e.id DESC LIMIT ?5 * 2
         ), replies AS MATERIALIZED (
            SELECT CASE WHEN m.kind IN ('assistant','legacy-assistant') THEN m.id ELSE (
                SELECT a.id FROM events a WHERE a.session=m.session AND a.turn=m.turn AND a.seq>m.seq
                AND a.kind IN ('assistant','legacy-assistant') AND a.searchable!=''
                AND (?3 IS NULL OR a.project IS NULL OR a.project=?3)
                AND (?6 IS NULL OR a.recorded>=?6) AND (?7 IS NULL OR a.recorded BETWEEN 1 AND ?7)
                AND NOT EXISTS(SELECT 1 FROM suppression WHERE source=a.id)
                ORDER BY a.seq DESC LIMIT 1
            ) END AS id,CASE WHEN m.kind IN ('user','legacy-user') THEN m.score * 0.5 ELSE m.score END AS score FROM matches m
         )
         SELECT e.id,e.session,e.seq,CASE WHEN s.audience='owner' OR e.actor IS NULL THEN e.kind ELSE e.kind||' '||e.actor END,
                e.recorded,e.searchable,e.turn
         FROM (SELECT id,MIN(score) AS score FROM replies GROUP BY id) r
         JOIN events e ON e.id=r.id JOIN sessions s ON s.id=e.session
         ORDER BY r.score,e.id DESC LIMIT ?5",
    ))?;
    sql(sql(stmt.query_map(params![query, audience, project, exclude, limit as i64, span.from, span.to], row))?.collect())
}

/// When, for a search: from the start of one day to the end of another.
#[derive(Clone, Copy, Default)]
pub struct Span {
    pub from: Option<i64>,
    pub to: Option<i64>,
    /// Tool output too: the agent searching, not recall.
    tools: bool,
    assistant: bool,
    relative: bool,
}

impl Span {
    /// `YYYY-MM-DD` dates, in local time, either one left out.
    pub fn parse(after: Option<&str>, before: Option<&str>) -> std::result::Result<Self, String> {
        let day = |text: Option<&str>, end: bool| -> std::result::Result<Option<i64>, String> {
            let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) else { return Ok(None) };
            let bad = || format!("{text:?} isn't a date like 2026-12-31");
            let mut parts = text.splitn(3, '-').map(|v| v.parse::<i32>().map_err(|_| bad()));
            let (year, month, date) = (parts.next().ok_or_else(bad)??, parts.next().ok_or_else(bad)??, parts.next().ok_or_else(bad)??);
            // SAFETY: libc::tm is a plain C struct. mktime normalizes local calendar time.
            let mut local: libc::tm = unsafe { std::mem::zeroed() };
            (local.tm_year, local.tm_mon, local.tm_mday, local.tm_isdst) = (year - 1900, month - 1, date, -1);
            if end {
                (local.tm_hour, local.tm_min, local.tm_sec) = (23, 59, 59);
            }
            let time = unsafe { crate::os::mktime(&mut local) };
            if time < 0 || local.tm_mday != date || local.tm_mon != month - 1 { Err(bad()) } else { Ok(Some(time)) }
        };
        Ok(Span { from: day(after, false)?, to: day(before, true)?, ..Self::default() })
    }

    pub fn with_period(mut self, period: &str, now: u64) -> Result<Self> {
        let period = period.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
        let today = session::local(now);
        let monday = -((today.wday as i32 + 6) % 7);
        let (start, end) = match period.as_str() {
            "today" => (0, 1),
            "yesterday" => (-1, 0),
            "this week" => (monday, monday + 7),
            "last week" => (monday - 7, monday),
            _ => {
                let days = period.strip_prefix("past ").and_then(|n| n.strip_suffix(" days"))
                    .and_then(|n| n.parse::<i32>().ok()).filter(|n| *n > 0 && *n <= i32::MAX - 31)
                    .ok_or("period must be today, yesterday, this week, last week, or past N days")?;
                (1 - days, 1)
            }
        };
        let boundary = |offset| {
            // SAFETY: mktime normalizes a local calendar day, including DST.
            let mut local: libc::tm = unsafe { std::mem::zeroed() };
            (local.tm_year, local.tm_mon, local.tm_mday, local.tm_isdst) =
                (today.year - 1900, today.month as i32 - 1, today.day as i32 + offset, -1);
            unsafe { crate::os::mktime(&mut local) }
        };
        let from = boundary(start);
        let to = boundary(end) - 1;
        self.from = Some(self.from.map_or(from, |date| date.max(from)));
        self.to = Some(self.to.map_or(to, |date| date.min(to)));
        self.relative = true;
        Ok(self)
    }

    pub fn with_role(mut self, role: Option<&str>) -> Result<Self> {
        match role {
            None => {}
            Some("assistant") => self.assistant = true,
            _ => return Err("role must be assistant".into()),
        }
        Ok(self)
    }

    fn resolved(mut self, query: &str) -> Self {
        if !self.relative && let Some((lower, date)) = named_day(query) {
            if lower {
                self.from = Some(self.from.map_or(date, |start| start.max(date)));
            } else {
                self.to = Some(self.to.map_or(date, |end| end.min(date)));
            }
        }
        self
    }
}

fn conversation_period(query: &str) -> Option<regex::Captures<'_>> {
    static PERIOD: OnceLock<regex::Regex> = OnceLock::new();
    PERIOD.get_or_init(|| regex::Regex::new(
        r"(?i)^(?:(?:what|which topics) did we (?:discuss|talk about|cover|decide)|(?:what|which (?P<subject>.+?)) did you (?:say|recommend|suggest|advise|reply|answer)(?: about (?P<topic>.+?))?|(?:recap|summarize) (?:our (?:conversation|chat|discussion)s?(?: from)?|what we (?:discussed|talked about))) (?:during |in |over |from )?(?P<period>today|yesterday|this week|last week|past [0-9]+ days|the past [0-9]+ days)[?.! ]*$",
    ).expect("static conversation date pattern")).captures(query.trim())
}

fn assistant_question(query: &str) -> bool {
    static ASSISTANT: OnceLock<regex::Regex> = OnceLock::new();
    static QUESTION: OnceLock<regex::Regex> = OnceLock::new();
    let question = query.trim();
    let asks = question.ends_with('?') || QUESTION.get_or_init(|| regex::Regex::new(
        r"(?i)^(?:what|which|where|when|why|how|who|did|do you remember|can you (?:recall|remind|tell)|remind me|recall|find|show me|repeat|quote|summarize)\b",
    ).expect("static question pattern")).is_match(question);
    asks && ASSISTANT.get_or_init(|| regex::Regex::new(
        r"(?i)\b(?:(?:did|had) you (?:recommend\w*|suggest\w*|advis\w*|tell|say|answer\w*|reply|offer\w*|propos\w*)|you (?:recommended|suggested|advised|said|answered|replied|proposed)|(?:your (?:earlier |previous |original |last )|was your )(?:answer|reply|recommendation|suggestion|advice))\b",
    ).expect("static assistant question pattern")).is_match(query)
}

/// Embed the topic of a request to recall a reply, without its speech act.
fn embedding_query(query: &str, span: Span) -> std::borrow::Cow<'_, str> {
    if !span.assistant {
        return query.into();
    }
    static CUE: OnceLock<regex::Regex> = OnceLock::new();
    let topic = CUE.get_or_init(|| regex::Regex::new(
        r"(?i)\b(?:did you|had you) (?:recommend\w*|suggest\w*|advis\w*|tell|say|answer\w*|reply|offer\w*|propos\w*)\b",
    ).expect("static assistant cue pattern")).replace(query, "");
    if terms(&topic).is_empty() { query.into() } else { topic }
}

fn calendar_hits(db: &Connection, audience: &str, project: Option<i64>, exclude: Option<i64>, limit: usize, span: Span, order: Order) -> Result<Vec<Hit>> {
    let chronological = if order == Order::Oldest { "e.recorded ASC,e.id ASC" } else { "e.recorded DESC,e.id DESC" };
    let mut stmt = sql(db.prepare(&format!(
        "SELECT e.id,e.session,e.seq,CASE WHEN s.audience='owner' OR e.actor IS NULL THEN e.kind ELSE e.kind||' '||e.actor END,e.recorded,e.searchable,e.turn
         FROM events e JOIN sessions s ON s.id=e.session
         WHERE s.audience=?1 AND (?2 IS NULL OR e.project IS NULL OR e.project=?2)
         AND (?3 IS NULL OR e.session!=?3) AND e.recorded>=MAX(1,COALESCE(?4,1)) AND (?5 IS NULL OR e.recorded<=?5)
         AND e.kind IN ('user','assistant','legacy-user','legacy-assistant','correction') AND e.searchable!=''
         AND (NOT ?6 OR e.kind IN ('assistant','legacy-assistant'))
         AND NOT EXISTS(SELECT 1 FROM suppression WHERE source=e.id)
         ORDER BY {chronological} LIMIT ?7"
    )))?;
    sql(sql(stmt.query_map(params![audience, project, exclude, span.from, span.to, span.assistant, limit as i64], row))?.collect())
}

/// Each conversation with messages between the dates, once: when, how many,
/// and how it began. A busy day has more messages than a page of hits, but
/// seldom more conversations.
fn calendar_sessions(db: &Connection, audience: &str, exclude: Option<i64>, limit: usize, span: Span, order: Order) -> Result<String> {
    let first = if order == Order::Oldest { "ASC" } else { "DESC" };
    let mut stmt = sql(db.prepare(&format!(
        "WITH found AS (
            SELECT e.id,e.session,e.seq,e.kind,e.recorded,e.searchable FROM events e JOIN sessions s ON s.id=e.session
            WHERE s.audience=?1 AND (?2 IS NULL OR e.session!=?2)
            AND e.recorded>=MAX(1,COALESCE(?3,1)) AND (?4 IS NULL OR e.recorded<=?4)
            AND e.kind IN ('user','assistant','legacy-user','legacy-assistant','correction') AND e.searchable!=''
            AND NOT EXISTS(SELECT 1 FROM suppression WHERE source=e.id)
         )
         SELECT f.session,s.alias,MIN(f.recorded),MAX(f.recorded),COUNT(*),SUM(f.kind IN ('user','legacy-user','correction')),
            (SELECT u.session||'#'||u.seq||char(10)||u.searchable FROM found u WHERE u.session=f.session
             ORDER BY u.kind NOT IN ('user','legacy-user','correction'),u.seq LIMIT 1)
         FROM found f JOIN sessions s ON s.id=f.session
         GROUP BY f.session ORDER BY MIN(f.recorded) {first},f.session {first} LIMIT ?5"
    )))?;
    let rows: Vec<(String, i64, i64, i64, i64, String)> = sql(sql(stmt.query_map(
        params![audience, exclude, span.from, span.to, (limit + 1) as i64],
        |r| Ok((r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
    ))?.collect())?;
    if rows.is_empty() {
        return Ok("no past messages in the requested period".into());
    }
    let more = rows.len() > limit;
    let mut out = format!("{} conversation(s) in that period, each once:\n", rows.len().min(limit));
    for (alias, from, to, messages, said, opening) in rows.into_iter().take(limit) {
        let (reference, text) = opening.split_once('\n').unwrap_or(("", &opening));
        out.push_str(&format!(
            "\n• session {alias} · {} to {} · {messages} message(s), {said} from the user\n  {reference} {}\n",
            session::fmt_datetime(from as u64),
            session::fmt_datetime(to as u64),
            serde_json::json!(session::clip(text, 200)),
        ));
    }
    if more {
        out.push_str("\nThere are more: raise limit, or narrow the dates.\n");
    }
    out.push_str("\nRead one with session_id and evidence true.\n");
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Best,
    Newest,
    Oldest,
}

/// What the agent finds when it searches itself: by words, and with the
/// search models by meaning too, in any project of this audience.
pub fn search(p: &Paths, audience: &str, query: &str, exclude: &str, limit: usize, span: Span, order: Order) -> Result<String> {
    let span = span.resolved(query);
    if audience == OWNER {
        let _ = session::list(p);
    }
    let db = open(p)?;
    let exclude = key(&db, p, exclude)?;
    if query.trim().is_empty() && !span.assistant {
        return calendar_sessions(&db, audience, exclude, limit, span, order);
    }
    let mut hits = if query.trim().is_empty() {
        calendar_hits(&db, audience, None, exclude, limit, span, order)?
    } else {
        lexical(&db, audience, None, exclude, query, (limit * 4).max(64), Span { tools: true, ..span })?
    };
    distinct(&mut hits, (limit * 4).max(64));
    let mut score: HashMap<i64, f64> = hits.iter().enumerate().map(|(rank, h)| (h.event, 1. / (61 + rank) as f64)).collect();
    if !query.trim().is_empty() && worker::semantic(p)
        && let Ok((model, embedding)) = worker::embed(p, &embedding_query(query, span), true, Duration::from_millis(2_000))
    {
        let semantic = vectors(&db, audience, None, exclude, &model, &embedding, span)?;
        for (rank, hit) in semantic.into_iter().enumerate() {
            *score.entry(hit.event).or_insert(0.) += 1. / (61 + rank) as f64;
            merge_hit(&mut hits, hit);
        }
    }
    if !query.trim().is_empty() {
        // Ranked as recall ranks them: what decides something before what asks.
        let worth: HashMap<i64, f64> = hits.iter().map(|h| Ok((h.event, worth(&db, h)?))).collect::<Result<_>>()?;
        hits.sort_by(|a, b| {
            (score[&b.event] * worth[&b.event]).total_cmp(&(score[&a.event] * worth[&a.event])).then_with(|| b.event.cmp(&a.event))
        });
        distinct(&mut hits, limit);
        if let Some(identifier) = literal_identifier(query).map(str::to_lowercase)
            && let Some(index) = hits.iter().position(|h| h.text.to_lowercase().contains(&identifier))
        {
            hits[..=index].rotate_right(1);
        }
    }
    hits.truncate(limit);
    match order {
        Order::Best => {}
        Order::Newest => hits.sort_by(|a, b| b.recorded.cmp(&a.recorded).then_with(|| b.event.cmp(&a.event))),
        Order::Oldest => hits.sort_by(|a, b| a.recorded.cmp(&b.recorded).then_with(|| a.event.cmp(&b.event))),
    }
    let learned = if !query.trim().is_empty() && !span.assistant && order == Order::Best {
        facts(&db, audience, None, query, span)?
    } else {
        vec![]
    };
    if hits.is_empty() && learned.is_empty() {
        if query.is_empty() {
            return Ok("no past messages in the requested period".into());
        }
        return Ok(format!("no past session mentions {query:?}"));
    }
    let mut out = format!("{} matching message(s):\n", hits.len());
    if !learned.is_empty() {
        out.push_str("\nLearned from what the user said:\n");
        for fact in learned {
            if let Some(i) = hits.iter().position(|hit| hit.reference() == fact.reference) {
                let hit = hits.remove(i);
                let alias: String = sql(db.query_row("SELECT alias FROM sessions WHERE id=?1", [hit.session], |r| r.get(0)))?;
                out.push_str(&format!("• session {alias} · "));
            }
            out.push_str(&fact.line());
        }
    }
    for hit in hits {
        let alias: String = sql(db.query_row(
            "SELECT alias FROM sessions WHERE id=?1",
            [hit.session],
            |r| r.get(0),
        ))?;
        let when = if hit.recorded == 0 { "unknown date".into() } else { session::fmt_datetime(hit.recorded) };
        let note = newer(&db, hit.event, audience, None, span)?.map(|r| format!("; newer: {r}")).unwrap_or_default();
        out.push_str(&format!(
            "\n• session {alias} · {} [{}; {when}{note}]\n  {}\n",
            hit.reference(),
            hit.kind,
            hit_snippet(&hit, query, 320)
        ));
        if span.assistant && let Some((reference, kind, text)) = other_side(&db, &hit, None, span)? {
            out.push_str(&format!("  {reference} [{kind}] {}\n", snippet(&text, query, 200)));
        }
    }
    Ok(out)
}

fn merge_hit(hits: &mut Vec<Hit>, hit: Hit) {
    if let Some(existing) = hits.iter_mut().find(|h| h.event == hit.event) {
        existing.passage = hit.passage;
    } else {
        hits.push(hit);
    }
}

fn hit_snippet(hit: &Hit, query: &str, most: usize) -> String {
    if hit.text.chars().count() > most
        && let Some(index) = hit.passage
        && let Some(part) = worker::parts(&hit.text).get(index)
    {
        return session::clip(part, most);
    }
    snippet(&hit.text, query, most)
}

fn literal_identifier(query: &str) -> Option<&str> {
    query
        .split_whitespace()
        .map(|word| {
            word.trim_matches(|c: char| matches!(c, '`' | ',' | '?' | '!' | '(' | ')' | '"'))
        })
        .find(|w| {
            w.len() >= 3
                && (w.contains('/')
                    || w.starts_with("--")
                    || w.contains('_')
                    || (w.chars().any(|c| c.is_ascii_digit())
                        && w.chars().any(|c| c.is_ascii_uppercase())))
        })
}

fn snippet(text: &str, query: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    // Lowercase changes the length of some letters (İ, ẞ): where each one
    // starts in both, to find the place in the text.
    let mut lower = String::with_capacity(text.len());
    let mut starts = Vec::with_capacity(text.len());
    for (i, c) in text.char_indices() {
        starts.push((lower.len(), i));
        lower.extend(c.to_lowercase());
    }
    // Sweep matches by their end. The latest start for each term gives
    // the tightest passage ending here that includes all available terms.
    let mut words = terms(query);
    let identifier = words.len();
    if let Some(id) = literal_identifier(query) {
        words.push(id.to_lowercase());
    }
    let mut streams: Vec<_> = words.iter().enumerate().map(|(i, word)| {
        lower.match_indices(word).map(move |(offset, _)| (offset + word.len(), offset, i)).peekable()
    }).collect();
    let mut latest = vec![None; words.len()];
    let mut best = None;
    let mut begin = 0;
    while let Some((until, offset, i)) = streams.iter_mut().filter_map(|stream| stream.peek().copied()).min() {
        streams[i].next();
        let start = starts.partition_point(|&(l, _)| l <= offset) - 1;
        let end = starts.partition_point(|&(l, _)| l < until);
        latest[i] = Some(start);
        let mut first = end;
        let mut count = 0;
        let mut exact = false;
        for (j, &at) in latest.iter().enumerate() {
            if let Some(at) = at && end - at <= most {
                exact |= j == identifier;
                count += usize::from(j != identifier);
                first = first.min(at);
            }
        }
        let score = (exact, count, most - (end - first), usize::MAX - first);
        if first < end && best.is_none_or(|old| score > old) {
            best = Some(score);
            begin = first.saturating_sub(90).max(end.saturating_sub(most));
        }
    }
    session::clip(&text[starts[begin].1..], most)
}

pub fn archive(p: &Paths, alias: &str, audience: &str) -> Result<Vec<Value>> {
    let db = open(p)?;
    let id = key(&db, p, alias)?.ok_or("unknown session")?;
    let mut stmt = sql(db.prepare(
        "SELECT b.body FROM events e JOIN payloads b ON b.id=e.payload
        JOIN sessions s ON s.id=e.session WHERE e.session=?1 AND s.audience=?2
        AND e.kind NOT IN ('legacy-summary','summary') ORDER BY e.seq",
    ))?;
    let rows = sql(stmt.query_map(params![id, audience], |r| r.get::<_, String>(0)))?;
    rows.map(|r| decode(&sql(r)?)).collect()
}

/// Read a fixed prefix of a session. The cursor records the high-water
/// sequence and the next unread byte. Access and suppression are live.
pub fn session_page(
    p: &Paths, audience: &str, project: Option<i64>, session_id: Option<&str>,
    cursor: Option<&str>, limit: usize,
) -> Result<Value> {
    const PAGE_BYTES: usize = 8_000;
    let scope = project.unwrap_or(0);
    let position = cursor.map(|cursor| {
        let parts: Vec<i64> = cursor.split(':').map(str::parse).collect::<std::result::Result<_, _>>()
            .map_err(|_| "invalid evidence cursor")?;
        match parts.as_slice() {
            &[id, end, seq, offset, cursor_scope] if id > 0 && end >= seq && seq > 0 && offset >= 0 && cursor_scope == scope => Ok((id, end, seq, offset as usize)),
            _ => Err("invalid evidence cursor"),
        }
    }).transpose()?;
    let id = if let Some((id, ..)) = position {
        id
    } else {
        let id = session_id.ok_or("session_id or cursor is required for evidence mode")?.trim();
        if let Ok(id) = id.parse::<i64>() {
            id
        } else {
            let meta = session::resolve_scoped(p, id, audience).ok_or("session evidence unavailable")?;
            key(&open(p)?, p, &meta.id)?.ok_or("session evidence unavailable")?
        }
    };
    let mut db = open(p)?;
    let tx = sql(db.transaction())?;
    let (alias, last): (String, i64) = sql(tx.query_row(
        "SELECT s.alias,COALESCE((SELECT MAX(seq) FROM events WHERE session=s.id),0)
         FROM sessions s WHERE s.id=?1 AND s.audience=?2 AND
         (?3 IS NULL OR EXISTS(SELECT 1 FROM events e WHERE e.session=s.id AND (e.project IS NULL OR e.project=?3)
            AND e.kind IN ('user','assistant','legacy-user','legacy-assistant','correction')))",
        params![id, audience, project], |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional())?.ok_or("session evidence unavailable")?;
    let (_, end, from, offset) = position.unwrap_or((id, last, 1, 0));
    let mut stmt = sql(tx.prepare(
        "SELECT e.seq,CASE WHEN e.kind IN ('user','legacy-user','correction') THEN 'user' ELSE 'assistant' END,e.recorded,
                CASE WHEN s.audience='owner' THEN NULL ELSE e.actor END,b.body
         FROM events e JOIN sessions s ON s.id=e.session JOIN payloads b ON b.id=e.payload
         WHERE e.session=?1 AND e.seq BETWEEN ?2 AND ?3
         AND (?4 IS NULL OR e.project IS NULL OR e.project=?4)
         AND e.kind IN ('user','assistant','legacy-user','legacy-assistant','correction') AND e.searchable!=''
         AND NOT EXISTS(SELECT 1 FROM suppression WHERE source=e.id)
         ORDER BY e.seq LIMIT ?5",
    ))?;
    let mut rows = sql(stmt.query(params![id, from, end, project, (limit + 1) as i64]))?;
    let mut messages = Vec::new();
    let mut next = None;
    let mut available = PAGE_BYTES;
    while let Some(row) = sql(rows.next())? {
        let seq: i64 = sql(row.get(0))?;
        let offset = if seq == from { offset } else { 0 };
        if messages.len() == limit || available < 4 {
            next = Some(format!("{id}:{end}:{seq}:{offset}:{scope}"));
            break;
        }
        let body: String = sql(row.get(4))?;
        let text = session::text_of(&decode(&body)?);
        let rest = text.get(offset..).ok_or("invalid evidence cursor offset")?;
        let take = session::floor_char(rest, rest.len().min(available));
        let continued = take < rest.len();
        messages.push(serde_json::json!({
            "reference": format!("{id}#{seq}"), "role": sql(row.get::<_, String>(1))?,
            "recorded": sql(row.get::<_, i64>(2))?, "actor": sql(row.get::<_, Option<String>>(3))?,
            "text": &rest[..take], "continued": continued, "offset": offset,
        }));
        available -= take;
        if continued {
            next = Some(format!("{id}:{end}:{seq}:{}:{scope}", offset + take));
            break;
        }
    }
    Ok(serde_json::json!({"session_id": alias, "messages": messages, "next_cursor": next}))
}

pub fn evidence(p: &Paths, audience: &str, reference: &str) -> Result<String> {
    let (id, seq) = reference
        .split_once('#')
        .ok_or("expected session#event reference")?;
    let id: i64 = id.parse().map_err(|_| "invalid session key")?;
    let seq: i64 = seq.parse().map_err(|_| "invalid event sequence")?;
    let db = open(p)?;
    let mut stmt = sql(db.prepare(
        "SELECT e.id,e.session,e.seq,CASE WHEN s.audience='owner' OR e.actor IS NULL THEN e.kind ELSE e.kind||' '||e.actor END,e.recorded,e.searchable,e.turn FROM events e
        JOIN sessions s ON s.id=e.session WHERE s.audience=?1 AND e.session=?2
        AND e.seq BETWEEN ?3 AND ?4 AND (e.seq=?5 OR NOT EXISTS(SELECT 1 FROM suppression WHERE source=e.id))
        ORDER BY e.seq",
    ))?;
    let hits: Vec<_> = sql(sql(stmt.query_map(
        params![audience, id, seq.saturating_sub(2), seq.saturating_add(2), seq],
        row,
    ))?
    .collect())?;
    if !hits.iter().any(|e| e.seq == seq) {
        return Err("memory reference unavailable".into());
    }
    Ok(hits
        .iter()
        .map(|e| {
            format!(
                "{} [{}] {}\n",
                e.reference(),
                e.kind,
                session::clip(&e.text, 1600)
            )
        })
        .collect())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RecallMode {
    Lexical,
    Hybrid,
    Reranked,
}

/// What's from the active project, and what isn't from any. With no project
/// selected, that's everything the audience may see.
///
/// No reranking: it found no more in LongMemEval or in bench/memory_eval.py,
/// and took about a second before every message.
pub fn recall(p: &Paths, ctl: &crate::rt::Controls, query: &str) -> Result<String> {
    recall_mode(p, ctl, query, RecallMode::Hybrid, false)
}

pub fn recall_mode(
    p: &Paths,
    ctl: &crate::rt::Controls,
    query: &str,
    mode: RecallMode,
    evaluation: bool,
) -> Result<String> {
    let (query, span) = recall_query(query, crate::prompt::today());
    let (db, audience, project, hits) = rank(p, ctl, query, mode, evaluation, span)?;
    show(&db, &audience, project, query, mode, &hits, span)
}

/// What recall found, best first, before it's cut to what the agent sees.
/// For evaluation: the references only.
pub fn ranked(p: &Paths, ctl: &crate::rt::Controls, query: &str, mode: RecallMode) -> Result<Vec<String>> {
    let (query, span) = recall_query(query, crate::prompt::today());
    Ok(rank(p, ctl, query, mode, true, span)?.3.iter().map(Hit::reference).collect())
}

fn recall_query(query: &str, now: u64) -> (&str, Span) {
    let span = Span { assistant: assistant_question(query), ..Span::default() };
    if let Some(cues) = conversation_period(query)
        && let Some(period) = cues.name("period")
        && let Ok(span) = span.with_period(period.as_str().trim_start_matches("the "), now)
    {
        return (cues.name("topic").or_else(|| cues.name("subject")).map_or("", |topic| topic.as_str()), span);
    }
    (query, span.resolved(query))
}

/// Messages that match the query, best first.
fn rank(
    p: &Paths,
    ctl: &crate::rt::Controls,
    query: &str,
    mode: RecallMode,
    evaluation: bool,
    span: Span,
) -> Result<(Connection, String, Option<i64>, Vec<Hit>)> {
    let db = open(p)?;
    let audience = crate::rt::lock(&ctl.audience).clone();
    let project = active_project(p, ctl)?;
    let alias = crate::rt::lock(&ctl.session_id).clone();
    let exclude = key(&db, p, &alias)?;
    let wait = |ms| Duration::from_millis(if evaluation { 30_000 } else { ms });
    if query.is_empty() && span.relative {
        let hits = calendar_hits(&db, &audience, project, exclude, 24, span, Order::Newest)?;
        return Ok((db, audience, project, hits));
    }
    let mut hits = lexical(&db, &audience, project, exclude, query, 64, span)?;
    distinct(&mut hits, 32);
    let mut score = HashMap::new();
    for (rank, hit) in hits.iter().enumerate() {
        score.insert(hit.event, 1.0 / (61 + rank) as f64);
    }
    // The models may have to be loaded first, which takes a second or two.
    if mode != RecallMode::Lexical
        && let Ok((model, embedding)) = worker::embed(p, &embedding_query(query, span), true, wait(2_000))
    {
        let mut semantic = vectors(&db, &audience, project, exclude, &model, &embedding, span)?;
        distinct(&mut semantic, 32);
        for (rank, hit) in semantic.into_iter().enumerate() {
            *score.entry(hit.event).or_insert(0.) += 1. / (61 + rank) as f64;
            merge_hit(&mut hits, hit);
        }
    }
    let worth: HashMap<i64, f64> = hits
        .iter()
        .map(|h| Ok((h.event, worth(&db, h)?)))
        .collect::<Result<_>>()?;
    hits.sort_by(|a, b| {
        (score[&b.event] * worth[&b.event])
            .total_cmp(&(score[&a.event] * worth[&a.event]))
            .then_with(|| b.event.cmp(&a.event))
    });
    distinct(&mut hits, 24);
    if mode == RecallMode::Reranked && hits.len() > 1 {
        let ranked = hits
            .iter()
            .map(|h| hit_snippet(h, query, 800))
            .collect::<Vec<_>>();
        if let Ok(scores) = worker::rerank(p, query, ranked, wait(1_000))
            && scores.len() == hits.len()
        {
            // One more opinion, next to the two that found them.
            let mut order: Vec<(i64, f64)> = hits.iter().zip(scores).map(|(h, s)| (h.event, s)).collect();
            order.sort_by(|a, b| b.1.total_cmp(&a.1));
            let order: HashMap<i64, f64> = order
                .into_iter()
                .enumerate()
                .map(|(rank, (id, _))| (id, (score[&id] + 1. / (61 + rank) as f64) * worth[&id]))
                .collect();
            hits.sort_by(|a, b| order[&b.event].total_cmp(&order[&a.event]));
        }
    }
    if let Some(identifier) = literal_identifier(query).map(str::to_lowercase)
        && let Some(index) = hits
            .iter()
            .position(|h| h.text.to_lowercase().contains(&identifier))
    {
        hits[..=index].rotate_right(1);
    }
    Ok((db, audience, project, hits))
}

/// What the agent sees: what was learned leads to the messages that say it.
/// Those are shown, in their own words, and then the exchanges where something
/// else was found: the message, and under it the other side. What was said is
/// often in the user's message, and what it was about in the reply.
fn show(db: &Connection, audience: &str, project: Option<i64>, query: &str, mode: RecallMode, hits: &[Hit], span: Span) -> Result<String> {
    // More items, shorter, for questions about how many or when, made answers
    // worse on LongMemEval (70.6% to 63.6%): the details got crowded out.
    let learned = if mode == RecallMode::Lexical || span.relative || span.assistant { vec![] } else { facts(db, audience, project, query, span)? };
    let mut lines: Vec<(String, String)> = vec![];
    for fact in &learned {
        if !lines.iter().any(|(reference, _)| *reference == fact.reference) {
            lines.push((fact.reference.clone(), fact.line()));
        }
    }
    let mut shown: HashSet<String> = lines.iter().map(|(r, _)| r.clone()).collect();
    for hit in hits {
        let reference = hit.reference();
        if lines.len() >= 8 {
            break;
        }
        if !shown.insert(reference.clone()) {
            continue;
        }
        let when = if hit.recorded == 0 {
            "unknown date".into()
        } else {
            session::fmt_datetime(hit.recorded)
        };
        let note = newer(db, hit.event, audience, project, span)?
            .map(|r| format!("; newer: {r}"))
            .unwrap_or_default();
        let place = place(db, audience, project, hit.event)?;
        let text = serde_json::json!(hit_snippet(hit, query, 320));
        let mut line = format!("{reference} [{}; {when}{place}{note}] {text}\n", hit.kind);
        if let Some((other, kind, text)) = other_side(db, hit, project, span)?
            && shown.insert(other.clone())
        {
            line.push_str(&format!("  {other} [{kind}] {}\n", serde_json::json!(snippet(&text, query, 200))));
        }
        lines.push((reference, line));
    }
    let mut out = String::new();
    for (_, line) in lines {
        if out.len() + line.len() > 5000 {
            break;
        }
        out.push_str(&line);
    }
    Ok(out)
}

/// The other side of a message's exchange: the user's message that started
/// the turn, or, for that message, the last reply in it.
fn other_side(db: &Connection, hit: &Hit, project: Option<i64>, span: Span) -> Result<Option<(String, String, String)>> {
    if hit.kind.ends_with("summary") {
        return Ok(None);
    }
    let kind = hit.kind.split(' ').next().unwrap_or("");
    let want = match kind {
        "user" => "assistant",
        "legacy-assistant" => "legacy-user",
        "legacy-user" => "legacy-assistant",
        _ => "user",
    };
    sql(db
        .query_row(
            "SELECT e.session||'#'||e.seq,CASE WHEN s.audience='owner' OR e.actor IS NULL THEN e.kind ELSE e.kind||' '||e.actor END,e.searchable
             FROM events e JOIN sessions s ON s.id=e.session
             WHERE e.session=?1 AND e.turn=?2
             AND (CASE WHEN ?4 IN ('assistant','legacy-assistant') THEN e.seq>?3 ELSE e.seq<?3 END)
             AND e.kind=?4 AND e.searchable!=''
             AND (?5 IS NULL OR e.project IS NULL OR e.project=?5)
             AND (?6 IS NULL OR e.recorded>=?6) AND (?7 IS NULL OR e.recorded<=?7)
             AND NOT EXISTS(SELECT 1 FROM suppression WHERE source=e.id)
             ORDER BY e.seq DESC LIMIT 1",
            params![hit.session, hit.turn, hit.seq, want, project, span.from, span.to],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional())
}

/// Names the project of an event, when several were searched.
fn place(db: &Connection, audience: &str, project: Option<i64>, event: i64) -> Result<String> {
    if audience != OWNER || project.is_some() {
        return Ok(String::new());
    }
    let alias: Option<String> = sql(db
        .query_row("SELECT p.alias FROM events e JOIN projects p ON p.id=e.project WHERE e.id=?1", [event], |r| r.get(0))
        .optional())?;
    Ok(alias.map(|a| format!("; project {}", a.escape_debug())).unwrap_or_default())
}

/// The same words more than once are one hit.
fn distinct(hits: &mut Vec<Hit>, most: usize) {
    let mut seen = HashSet::new();
    hits.retain(|h| seen.insert(words(&h.text)));
    hits.truncate(most);
}

/// How much a message says. Something was learned from it, or it decides
/// something. A question says little, however much it looks like the query.
fn worth(db: &Connection, hit: &Hit) -> Result<f64> {
    let learned: bool = sql(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM claims WHERE source=?1)",
        [hit.event],
        |r| r.get(0),
    ))?;
    if learned {
        return Ok(1.2);
    }
    let text = words(&hit.text);
    const SAYS: &[&str] = &[
        "because", "instead", "decided", "decide", "approve", "approved", "prefer", "always", "never", "switch", "replaces",
        "remember", "correction", "must", "from now on", "no longer",
    ];
    Ok(if hit.text.trim_end().ends_with('?') {
        0.7
    } else if SAYS.iter().any(|w| text.contains(&format!(" {w} "))) {
        1.2
    } else {
        1.
    })
}

/// A stored vector (little-endian f32s) times the query. Eight sums at once,
/// so the compiler can use the vector unit: this is most of a search's time.
fn dot(bytes: &[u8], query: &[f32]) -> f32 {
    let mut sums = [0f32; 8];
    let (whole, rest) = bytes.as_chunks::<32>();
    for (b, q) in whole.iter().zip(query.as_chunks::<8>().0) {
        for k in 0..8 {
            sums[k] += f32::from_le_bytes([b[4 * k], b[4 * k + 1], b[4 * k + 2], b[4 * k + 3]]) * q[k];
        }
    }
    let tail = rest.as_chunks::<4>().0.iter().zip(&query[whole.len() * 8..]).map(|(v, q)| f32::from_le_bytes(*v) * q).sum::<f32>();
    sums.iter().sum::<f32>() + tail
}

fn vectors(
    db: &Connection,
    audience: &str,
    project: Option<i64>,
    exclude: Option<i64>,
    model: &str,
    query: &[f32],
    span: Span,
) -> Result<Vec<Hit>> {
    // First the scores, from the vectors where they are: copying every
    // vector and text took most of the time. Then the texts of the best.
    let mut stmt = sql(db.prepare("SELECT e.id,e.kind,v.vector
        FROM embeddings v JOIN events e ON e.id=v.event JOIN sessions s ON s.id=e.session
        WHERE s.audience=?1 AND (?2 IS NULL OR e.project IS NULL OR e.project=?2) AND (?3 IS NULL OR e.session!=?3) AND v.model=?4 AND (?5 IS NULL OR e.recorded BETWEEN 1 AND ?5)
        AND NOT EXISTS(SELECT 1 FROM suppression WHERE source=e.id) AND e.kind NOT IN ('tool-text','legacy-tool')
        AND (?6 IS NULL OR e.recorded>=?6) AND (NOT ?7 OR e.kind IN ('assistant','legacy-assistant'))"))?;
    let mut rows = sql(stmt.query(params![audience, project, exclude, model, span.to, span.from, span.assistant]))?;
    let width = query.len() * 4;
    let mut best: Vec<(f32, i64, Option<usize>)> = Vec::new();
    while let Some(r) = sql(rows.next())? {
        let bytes = sql(r.get_ref(2).and_then(|v| v.as_blob().map_err(Into::into)))?;
        if bytes.is_empty() || bytes.len() % width != 0 {
            continue;
        }
        let reply = matches!(sql(r.get_ref(1).and_then(|v| v.as_str().map_err(Into::into)))?, "assistant" | "legacy-assistant");
        // An assistant reply's sentence vectors are for reply-focused search.
        // Ordinary user-fact recall still compares the whole reply.
        let vector_count = if reply && !span.assistant { 1 } else { bytes.len() / width };
        let mut scores = bytes.chunks_exact(width).take(vector_count).map(|one| dot(one, query));
        let whole = scores.next().unwrap_or(f32::NEG_INFINITY);
        let passage = scores.enumerate().filter(|(_, score)| score.is_finite())
            .reduce(|best, next| if next.1 > best.1 { next } else { best });
        // A short answer passage shares less surrounding context with the
        // question. Keep the ordinary recall threshold for user-fact searches.
        let threshold = if span.assistant { 0.50 } else { 0.55 };
        let cosine = whole.max(passage.map_or(f32::NEG_INFINITY, |(_, score)| score));
        if cosine < threshold || !cosine.is_finite() {
            continue;
        }
        let passage = passage.filter(|(_, score)| *score >= threshold).map(|(index, _)| index);
        let i = best.partition_point(|(value, ..)| *value > cosine);
        if i < 32 {
            best.insert(i, (cosine, sql(r.get(0))?, passage));
            best.truncate(32);
        }
    }
    drop(rows);
    let mut hit = sql(db.prepare("SELECT e.id,e.session,e.seq,CASE WHEN s.audience='owner' OR e.actor IS NULL THEN e.kind ELSE e.kind||' '||e.actor END,e.recorded,e.searchable,e.turn
        FROM events e JOIN sessions s ON s.id=e.session WHERE e.id=?1"))?;
    best.into_iter().map(|(_, id, passage)| {
        let mut h = sql(hit.query_row([id], row))?;
        h.passage = passage;
        Ok(h)
    }).collect()
}

/// Something learned, and the message that says so.
struct Fact {
    id: i64,
    reference: String,
    kind: String,
    recorded: u64,
    assertion: String,
    excerpt: String,
    text: String,
    /// The message isn't from another project, so it can be shown itself.
    here: bool,
    place: String,
    status: String,
    /// The message that changed it later.
    newer: Option<String>,
}

impl Fact {
    fn line(&self) -> String {
        let when = session::fmt_datetime(self.recorded);
        let mut note = self.place.clone();
        if let Some(r) = &self.newer {
            note.push_str(&format!("; newer: {r}"));
        }
        if self.status == "superseded" {
            note.push_str("; no longer current");
        }
        if self.here && !self.text.is_empty() {
            let text = serde_json::json!(around(&self.text, &self.excerpt));
            return format!("{} [{}; {when}{note}] {text}\n", self.reference, self.kind);
        }
        if self.status == "confirmed" {
            note.push_str("; corrected by the user");
        }
        let text = serde_json::json!(session::clip(&self.assertion, 400));
        format!("claim {} · {} [{when}{note}] {text}\n", self.id, self.reference)
    }
}

/// A message, or what's around this part of it if it's long.
fn around(text: &str, part: &str) -> String {
    if text.chars().count() <= 400 {
        return text.to_owned();
    }
    let at = text.find(part).unwrap_or(0);
    let from = text[..at].char_indices().rev().nth(120).map_or(0, |(i, _)| i);
    session::clip(&text[from..], 400)
}

// Filter every step, including intermediate links. UNION visits a claim
// at most once per depth and direction, even in cyclic or branching data.
const VISIBLE: &str = "WITH RECURSIVE visible AS NOT MATERIALIZED (
    SELECT c.* FROM claims c JOIN sessions s ON s.id=c.session JOIN events src ON src.id=c.source AND src.session=s.id
    WHERE s.audience=?2 AND (?3 IS NULL OR c.project IS NULL OR c.project=?3 OR c.kind='preference')
    AND (?4 IS NULL OR COALESCE(c.effective,c.recorded)<=?4)
    AND (?5 IS NULL OR COALESCE(c.effective,c.recorded)>=?5)
    AND NOT EXISTS(SELECT 1 FROM suppression WHERE source=c.source)
)";

fn newer(db: &Connection, event: i64, audience: &str, project: Option<i64>, span: Span) -> Result<Option<String>> {
    // Most installations have no learned revisions. Skip preparing a recursive query there.
    if !sql(db.query_row("SELECT EXISTS(SELECT 1 FROM relations)", [], |r| r.get::<_, bool>(0)))? {
        return Ok(None);
    }
    let mut stmt = sql(db.prepare(&format!("{VISIBLE},
        chain(id,depth) AS (
            SELECT id,0 FROM visible WHERE source=?1
            UNION SELECT m.id,depth+1 FROM chain JOIN relations r ON r.older=chain.id
            JOIN visible m ON m.id=r.newer WHERE r.kind='supersedes' AND depth<16
        )
        SELECT e.session||'#'||e.seq FROM chain JOIN claims c ON c.id=chain.id JOIN events e ON e.id=c.source
        WHERE c.source!=?1 ORDER BY c.recorded DESC,c.id DESC LIMIT 1")))?;
    sql(stmt.query_row(params![event, audience, project, span.to, span.from], |r| r.get(0)).optional())
}

fn facts(db: &Connection, audience: &str, project: Option<i64>, query: &str, span: Span) -> Result<Vec<Fact>> {
    let query = terms(query)
        .into_iter()
        .map(|v| format!("\"{v}\""))
        .collect::<Vec<_>>()
        .join(" OR ");
    if query.is_empty() {
        return Ok(vec![]);
    }
    let mut stmt = sql(db.prepare(&format!("{VISIBLE},
        picks AS MATERIALIZED (
          SELECT c.id, bm25(claim_fts) AS score FROM claim_fts JOIN visible c ON c.id=claim_fts.rowid
          WHERE claim_fts MATCH ?1 ORDER BY bm25(claim_fts),c.recorded DESC,c.id DESC LIMIT 4
        ), expanded(id,score,depth,direction) AS (
          SELECT id,score,0,0 FROM picks
          UNION SELECT m.id,score,depth+1,1 FROM expanded x JOIN relations r ON r.older=x.id
            JOIN visible m ON m.id=r.newer WHERE r.kind='supersedes' AND depth<16 AND direction>=0
          UNION SELECT m.id,score,depth+1,-1 FROM expanded x JOIN relations r ON r.newer=x.id
            JOIN visible m ON m.id=r.older WHERE r.kind='supersedes' AND depth<16 AND direction<=0
        )
        SELECT c.id,e.session||'#'||e.seq,CASE WHEN s.audience='owner' OR e.actor IS NULL THEN e.kind ELSE e.kind||' '||e.actor END,
          c.recorded,c.assertion,c.excerpt,e.searchable,(?3 IS NULL OR e.project IS NULL OR e.project=?3),c.status,e.id
        FROM (SELECT id, min(score) AS score FROM expanded GROUP BY id) x JOIN claims c ON c.id=x.id JOIN sessions s ON s.id=c.session JOIN events e ON e.id=c.source
        ORDER BY x.score,c.recorded DESC,c.id DESC")))?;
    let rows = sql(stmt.query_map(params![query, audience, project, span.to, span.from], |r| {
        Ok((
            Fact {
                id: r.get(0)?,
                reference: r.get(1)?,
                kind: r.get(2)?,
                recorded: r.get::<_, i64>(3)? as u64,
                assertion: r.get(4)?,
                excerpt: r.get(5)?,
                text: r.get(6)?,
                here: r.get(7)?,
                place: String::new(),
                status: r.get(8)?,
                newer: None,
            },
            r.get::<_, i64>(9)?,
        ))
    }))?;
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for row in rows {
        let (mut fact, event) = sql(row)?;
        if !seen.insert(event) {
            continue;
        }
        fact.newer = newer(db, event, audience, project, span)?;
        fact.place = place(db, audience, project, event)?;
        found.push(fact);
        if found.len() == 4 {
            break;
        }
    }
    Ok(found)
}

pub fn inspect(p: &Paths, id: &str) -> Result<String> {
    let id: i64 = id.parse().map_err(|_| "expected a claim number")?;
    let db = open(p)?;
    let (assertion, excerpt, reference, session, status, project): (String, String, String, String, String, Option<String>) =
        sql(db.query_row(
            "SELECT c.assertion,c.excerpt,e.session||'#'||e.seq,s.alias,
               c.status || CASE WHEN EXISTS(SELECT 1 FROM suppression WHERE source=e.id) THEN ' · hidden from recall' ELSE '' END,
               p.alias
             FROM claims c JOIN events e ON e.id=c.source JOIN sessions s ON s.id=c.session
             LEFT JOIN projects p ON p.id=c.project
             WHERE c.id=?1 AND s.audience='owner'",
            [id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional())?
        .ok_or("unknown claim")?;
    let project = project.as_deref().unwrap_or("profile");
    Ok(format!(
        "Claim {id} · {status} · {project}\n{assertion}\n\nSource {reference} · session {session}\n{excerpt}\n\nUse memory source {reference} for context, memory correct {id} <text> to correct it, or memory forget {id} to hide it from recall.",
    ))
}

/// The words of a text, so that case and punctuation don't hide a repetition.
pub(super) fn words(text: &str) -> String {
    let list: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    format!(" {} ", list.join(" "))
}

/// Whether a text cites an event of a session (or any event of it).
fn cites(text: &str, session: i64, seq: Option<i64>) -> bool {
    let mark = format!("{session}#");
    text.match_indices(&mark).any(|(at, _)| {
        let number: String = text[at + mark.len()..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        !text[..at].ends_with(char::is_alphanumeric)
            && !number.is_empty()
            && seq.is_none_or(|n| number == n.to_string())
    })
}

struct Record {
    id: i64,
    session: i64,
    seq: i64,
    project: Option<i64>,
    text: String,
}

fn records(tx: &Transaction<'_>) -> Result<Vec<Record>> {
    let mut stmt = sql(tx.prepare(
        "SELECT e.id,e.session,e.seq,e.project,e.searchable FROM events e
         JOIN sessions s ON s.id=e.session WHERE s.audience='owner'",
    ))?;
    sql(sql(stmt.query_map([], |r| {
        Ok(Record {
            id: r.get(0)?,
            session: r.get(1)?,
            seq: r.get(2)?,
            project: r.get(3)?,
            text: r.get(4)?,
        })
    }))?
    .collect())
}

/// Keep events out of automatic recall, and the answers that rest on them.
/// Returns them all, as session and seq, for memory plugins to forget.
fn hide(
    tx: &Transaction<'_>,
    all: &[Record],
    sources: &mut HashSet<i64>,
    subject: &str,
) -> Result<Vec<(i64, i64)>> {
    loop {
        let gone: Vec<&Record> = all.iter().filter(|r| sources.contains(&r.id)).collect();
        let citing: Vec<i64> = all
            .iter()
            .filter(|r| !sources.contains(&r.id) && r.text.contains('#'))
            .filter(|r| gone.iter().any(|g| cites(&r.text, g.session, Some(g.seq))))
            .map(|r| r.id)
            .collect();
        if citing.is_empty() {
            break;
        }
        sources.extend(citing);
    }
    for id in sources.iter() {
        sql(tx.execute(
            "INSERT INTO suppression VALUES(?1,?2) ON CONFLICT DO NOTHING",
            params![id, subject],
        ))?;
        sql(tx.execute("DELETE FROM embeddings WHERE event=?1", [id]))?;
    }
    Ok(all.iter().filter(|r| sources.contains(&r.id)).map(|r| (r.session, r.seq)).collect())
}

/// A session is about to be deleted: answers elsewhere that cite it go too.
pub(super) fn hide_session(tx: &Transaction<'_>, session: i64) -> Result<Vec<(i64, i64)>> {
    let all = records(tx)?;
    let mut sources = all
        .iter()
        .filter(|r| r.session == session || cites(&r.text, session, None))
        .map(|r| r.id)
        .collect();
    hide(tx, &all, &mut sources, "")
}

/// What to forget or correct: a learned claim, or an event by its reference.
struct Target {
    session: i64,
    turn: i64,
    project: Option<i64>,
    kind: String,
    subject: String,
    /// Claims that say the same.
    claims: Vec<i64>,
    sources: HashSet<i64>,
    /// How it was said.
    said: Vec<String>,
}

fn target(tx: &Transaction<'_>, name: &str) -> Result<Target> {
    if let Some((session, seq)) = name.split_once('#') {
        return sql(tx
            .query_row(
                "SELECT e.session,e.turn,e.project,e.id,e.searchable FROM events e
                 JOIN sessions s ON s.id=e.session
                 WHERE e.session=?1 AND e.seq=?2 AND s.audience='owner'",
                params![session.trim(), seq.trim()],
                |r| {
                    Ok(Target {
                        session: r.get(0)?,
                        turn: r.get(1)?,
                        project: r.get(2)?,
                        kind: "fact".into(),
                        subject: String::new(),
                        claims: vec![],
                        sources: HashSet::from([r.get(3)?]),
                        said: vec![r.get(4)?],
                    })
                },
            )
            .optional())?
        .ok_or_else(|| "unknown memory reference".into());
    }
    let (mut found, assertion) = sql(tx
        .query_row(
            "SELECT c.session,c.turn,c.project,c.kind,c.subject,c.assertion FROM claims c
             JOIN sessions s ON s.id=c.session WHERE c.id=?1 AND s.audience='owner'",
            [name],
            |r| {
                let assertion: String = r.get(5)?;
                Ok((
                    Target {
                        session: r.get(0)?,
                        turn: r.get(1)?,
                        project: r.get(2)?,
                        kind: r.get(3)?,
                        subject: r.get(4)?,
                        claims: vec![],
                        sources: HashSet::new(),
                        said: vec![assertion.clone()],
                    },
                    assertion,
                ))
            },
        )
        .optional())?
    .ok_or("unknown claim")?;
    let mut stmt = sql(tx.prepare(
        "SELECT c.id,c.source,c.excerpt,c.assertion FROM claims c JOIN sessions s ON s.id=c.session
         WHERE s.audience='owner' AND c.kind=?1 AND c.project IS ?2",
    ))?;
    let rows = sql(stmt.query_map(params![found.kind, found.project], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    }))?;
    for row in rows {
        let (id, source, excerpt, text) = sql(row)?;
        if words(&text) == words(&assertion) {
            found.claims.push(id);
            found.sources.insert(source);
            found.said.push(excerpt);
        }
    }
    Ok(found)
}

/// Hide the target's evidence and what repeats it word for word. Returns those
/// events.
fn hide_target(tx: &Transaction<'_>, t: &Target) -> Result<Vec<(i64, i64)>> {
    let all = records(tx)?;
    // A word or two, like "yes", isn't a repetition of anything.
    let said: Vec<String> = t
        .said
        .iter()
        .map(|v| words(v))
        .filter(|v| v.split_whitespace().count() >= 3)
        .collect();
    let mut sources = t.sources.clone();
    sources.extend(
        all.iter()
            .filter(|r| t.kind == "preference" || r.project == t.project)
            .filter(|r| {
                let text = words(&r.text);
                said.iter().any(|v| text.contains(v.as_str()))
            })
            .map(|r| r.id),
    );
    hide(tx, &all, &mut sources, &t.subject)
}

/// Evidence that may be about the same, which only the owner can tell.
fn related(tx: &Transaction<'_>, said: &str) -> Result<String> {
    let about = terms(said);
    let mut out = String::new();
    for hit in lexical(tx, OWNER, None, None, said, 12, Span { tools: true, ..Span::default() }.resolved(said))? {
        let text = words(&hit.text);
        let shared: Vec<&String> = about
            .iter()
            .filter(|w| text.contains(&format!(" {w} ")))
            .collect();
        let telling = shared.iter().filter(|w| w.chars().count() >= 4).count();
        if telling >= 2 || shared.iter().any(|w| w.contains(|c: char| c.is_ascii_digit())) {
            out.push_str(&format!("\n{} {}", hit.reference(), snippet(&hit.text, said, 320)));
        }
        if out.lines().count() > 5 {
            break;
        }
    }
    Ok(out)
}

pub fn forget(p: &Paths, name: &str) -> Result<String> {
    let mut db = open(p)?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let found = target(&tx, name)?;
    for id in &found.claims {
        // What replaced it also replaced what it had replaced. If nothing did,
        // that is still out of date.
        sql(tx.execute(
            "INSERT INTO relations SELECT n.newer,o.older,'supersedes' FROM relations n
             JOIN relations o ON o.newer=n.older WHERE n.older=?1 AND n.kind='supersedes'
             AND o.kind='supersedes' AND n.newer!=o.older ON CONFLICT DO NOTHING",
            [id],
        ))?;
        sql(tx.execute(
            "UPDATE claims SET status='superseded' WHERE id IN
             (SELECT older FROM relations WHERE newer=?1 AND kind='supersedes')",
            [id],
        ))?;
        sql(tx.execute("DELETE FROM claims WHERE id=?1", [id]))?;
    }
    let hidden = hide_target(&tx, &found)?;
    super::share::note_forgotten(p, &hidden)?;
    let hidden = hidden.len();
    let left = related(&tx, &found.said[0])?;
    sql(tx.commit())?;
    let mut out = if name.contains('#') {
        format!("Forgot {name}.")
    } else {
        format!("Forgot claim {name}.")
    };
    if hidden > found.sources.len() {
        let more = hidden - found.sources.len();
        out.push_str(&format!(" {more} more that repeat or cite it won't come up either."));
    }
    out.push_str(" The transcript still has the original.");
    if !left.is_empty() {
        out.push_str(&format!("\nThese may be about the same and were left alone:{left}"));
    }
    Ok(out)
}

pub fn correct(p: &Paths, name: &str, text: &str) -> Result<String> {
    if text.trim().is_empty() || text.len() > 2000 {
        return Err("correction must contain 1–2000 bytes".into());
    }
    let mut db = open(p)?;
    let tx = sql(db.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let found = target(&tx, name)?;
    super::share::note_forgotten(p, &hide_target(&tx, &found)?)?;
    append(
        &tx,
        found.session,
        found.turn,
        found.project,
        &[Event::new(
            "correction",
            serde_json::json!({"role":"user","content":text}),
        )],
    )?;
    let source = tx.last_insert_rowid();
    let subject = if found.subject.is_empty() {
        session::clip(text.trim(), 80).to_lowercase()
    } else {
        found.subject
    };
    sql(tx.execute("INSERT INTO claims(session,turn,project,kind,subject,assertion,status,recorded,source,excerpt,version)
        VALUES(?1,?2,?3,?4,?5,?6,'confirmed',?7,?8,?6,'owner-correction')",
        params![found.session,found.turn,found.project,found.kind,subject,text,session::now() as i64,source]))?;
    let new = tx.last_insert_rowid();
    for id in &found.claims {
        sql(tx.execute(
            "INSERT INTO relations VALUES(?1,?2,'supersedes') ON CONFLICT DO NOTHING",
            params![new, id],
        ))?;
    }
    sql(tx.commit())?;
    Ok(format!("Recorded correction as claim {new}."))
}

#[cfg(test)]
pub(super) fn claims_for_test(p: &Paths, query: &str) -> String {
    let db = open(p).unwrap();
    let found = facts(&db, OWNER, Some(project(&db, p).unwrap()), query, Span::default().resolved(query)).unwrap();
    let old = |f: &Fact| f.newer.is_some() || f.status == "superseded";
    found.iter().map(|f| format!("{} [{}] {}\n", f.id, if old(f) { "superseded" } else { &f.status }, f.assertion)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_memory::tests::{Home, exchange};

    #[test]
    fn a_named_day_can_start_the_period_or_end_it() {
        let since = |q: &str| Span::default().resolved(q).from;
        let as_of = |q: &str| Span::default().resolved(q).to;
        let start = |d: &str| Span::parse(Some(d), None).unwrap().from.unwrap();
        let end = |d: &str| Span::parse(None, Some(d)).unwrap().to.unwrap();
        assert_eq!(since("what changed since 2026-03-03?"), Some(start("2026-03-03")));
        assert_eq!(since("what changed after March 3, 2026?"), Some(end("2026-03-03") + 1));
        assert_eq!(as_of("what changed after March 3, 2026?"), None);
        assert_eq!(as_of("as of 2026-03-03 who owned it"), Some(end("2026-03-03")));
        assert_eq!(as_of("before 2026-03-03"), Some(start("2026-03-03") - 1));
        assert_eq!(since("after February 30, 2026"), None);
        assert_eq!(as_of("the migration 2026-03-03"), None, "on is a word, not the end of one");
        assert_eq!(recall_query("what did we decide since 2026-03-03", 0).1.from, Some(start("2026-03-03")));
    }

    #[test]
    fn a_long_paste_keeps_the_words_at_both_ends() {
        let paste: Vec<String> = (0..60).map(|n| format!("frame{n}")).collect();
        let words = terms(&format!("{} what port for staging", paste.join(" ")));
        assert_eq!(words.len(), 24);
        assert!(words.contains(&"frame0".into()) && words.contains(&"port".into()) && words.contains(&"staging".into()), "{words:?}");
        let fts = fts_query("set recall_mode in src/llm.rs");
        assert!(fts.contains("\"recall mode\"") && fts.contains("\"src llm rs\""), "{fts}");
    }

    #[test]
    fn local_periods_intersect_dates_and_only_constrain_conversation_questions() {
        let day = |d: &str| Span::parse(Some(d), None).unwrap().from.unwrap();
        let monday = day("2026-12-14") as u64;
        let sunday = day("2026-12-13") as u64;
        let bounds = |period, now| {
            let span = Span::default().with_period(period, now).unwrap();
            (span.from.unwrap(), span.to.unwrap())
        };
        assert_eq!(bounds("this week", sunday), (day("2026-12-07"), monday as i64 - 1));
        assert_eq!(bounds("this week", monday), (monday as i64, day("2026-12-21") - 1));
        assert_eq!(bounds("last week", monday), bounds("this week", sunday));
        assert_eq!(bounds("today", monday), (monday as i64, day("2026-12-15") - 1));
        assert_eq!(bounds("yesterday", monday), (sunday as i64, monday as i64 - 1));
        assert_eq!(bounds("past 2 days", monday), (sunday as i64, day("2026-12-15") - 1));
        assert!(Span::default().with_period("past 0 days", monday).is_err());
        assert_eq!(
            bounds("yesterday", day("2026-03-09") as u64),
            (day("2026-03-08"), day("2026-03-09") - 1),
        );

        let home = Home::new();
        let p = home.workspace("repo");
        let db = open(&p).unwrap();
        let prj = project(&db, &p).unwrap();
        for (d, text) in [
            ("2026-12-07", "We talked about coffee."),
            ("2026-12-08", "We talked about recycling."),
            ("2026-12-10", "We talked about composting."),
            ("2026-12-14", "The aurora happened last week, on Thursday."),
        ] {
            let (_, id) = exchange(&p, prj, text, "Noted.");
            db.execute("UPDATE events SET recorded=?1 WHERE session=?2", params![day(d), id]).unwrap();
        }
        let span = Span::parse(Some("2026-12-08"), Some("2026-12-11")).unwrap()
            .with_period("last week", monday).unwrap();
        let found = search(&p, OWNER, "", "", 3, span, Order::Oldest).unwrap();
        assert!(found.find("recycling").unwrap() < found.find("composting").unwrap(), "{found}");
        assert!(!found.contains("coffee") && !found.contains("aurora"), "{found}");
        let reversed = Span::parse(Some("2026-12-14"), None).unwrap()
            .with_period("last week", monday).unwrap();
        assert!(search(&p, OWNER, "", "", 3, reversed, Order::Newest).unwrap().starts_with("no past"));
        let one = search(&p, OWNER, "", "", 1, Span::default().with_period("last week", monday).unwrap(), Order::Oldest).unwrap();
        assert!(one.contains("coffee") && one.contains("There are more") && !one.contains("recycling"), "{one}");

        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        for (input, expected, absent) in [
            ("What did we discuss last week?", "composting", "aurora"),
            ("When did the aurora happen last week?", "aurora", ""),
            ("When did the aurora happen before 2026-12-14?", "aurora", ""),
        ] {
            let (query, span) = recall_query(input, monday);
            let (db, audience, project, hits) = rank(&p, &ctl, query, RecallMode::Lexical, false, span).unwrap();
            let found = show(&db, &audience, project, query, RecallMode::Lexical, &hits, span).unwrap();
            assert!(found.contains(expected) && (absent.is_empty() || !found.contains(absent)), "{found}");
        }
    }

    #[test]
    fn session_pages_keep_citations_and_a_fixed_end_while_rechecking_scope() {
        let home = Home::new();
        let p = home.workspace("repo");
        let other = home.workspace("other");
        let mut db = open(&p).unwrap();
        let here = project(&db, &p).unwrap();
        let there = project(&db, &other).unwrap();
        let long = "決定".repeat(6_000);
        let (alias, id) = exchange(&p, here, "What is our goal?", &long);
        let event = |kind: &str, text: &str| Event::new(kind, serde_json::json!({"role":kind,"content":text}));
        let tx = db.transaction().unwrap();
        append(&tx, id, 2, Some(here), &[event("user", "hidden evidence"), event("tool-text", "tool output"), event("assistant", "Open item: tests.")]).unwrap();
        append(&tx, id, 3, Some(there), &[event("user", "other project")]).unwrap();
        tx.commit().unwrap();
        let page = session_page(&p, OWNER, Some(here), Some(&alias), None, 1).unwrap();
        assert_eq!(page["messages"][0]["reference"], format!("{id}#1"));
        assert_eq!(page["messages"][0]["role"], "user");
        assert_eq!(page["messages"][0]["text"], "What is our goal?");
        let first_cursor = page["next_cursor"].as_str().unwrap();
        let room_a = room("@bot:x", "!a:x");
        let room_b = room("@bot:x", "!b:x");
        assert!(session_page(&p, &room_a, Some(here), None, Some(first_cursor), 8).is_err());
        assert!(session_page(&p, OWNER, Some(there), None, Some(first_cursor), 8).is_err());
        let elsewhere = session_page(&p, OWNER, Some(there), Some(&id.to_string()), None, 8).unwrap();
        assert_eq!(elsewhere["messages"].as_array().unwrap().len(), 1);
        assert_eq!(elsewhere["messages"][0]["text"], "other project");
        let tx = db.transaction().unwrap();
        tx.execute("INSERT INTO suppression SELECT id,'forgotten' FROM events WHERE session=?1 AND seq=3", [id]).unwrap();
        append(&tx, id, 4, Some(here), &[event("assistant", "appended after opening")]).unwrap();
        tx.commit().unwrap();

        let mut cursor = Some(first_cursor.to_owned());
        let mut assembled = String::new();
        let mut refs = Vec::new();
        while let Some(current) = cursor {
            let page = session_page(&p, OWNER, Some(here), None, Some(&current), 8).unwrap();
            for item in page["messages"].as_array().unwrap() {
                assert_eq!(item["role"], "assistant");
                refs.push(item["reference"].as_str().unwrap().to_owned());
                if item["reference"] == format!("{id}#2") {
                    assembled.push_str(item["text"].as_str().unwrap());
                } else {
                    assert_eq!(item["text"], "Open item: tests.");
                }
            }
            cursor = page["next_cursor"].as_str().map(str::to_owned);
        }
        assert_eq!(assembled, long);
        assert_eq!(refs, std::iter::repeat_n(format!("{id}#2"), 5).chain([format!("{id}#5")]).collect::<Vec<_>>());

        db.execute("UPDATE sessions SET audience=?1 WHERE id=?2", params![room_a, id]).unwrap();
        assert!(session_page(&p, OWNER, Some(here), None, Some(first_cursor), 8).is_err());
        assert!(session_page(&p, &room_b, Some(here), None, Some(first_cursor), 8).is_err());
        assert!(session_page(&p, &room_a, Some(here), None, Some(first_cursor), 8).is_ok());
    }

    #[test]
    fn assistant_filter_keeps_the_original_reply_and_question_together() {
        let home = Home::new();
        let p = home.workspace("repo");
        let db = open(&p).unwrap();
        let prj = project(&db, &p).unwrap();
        let (_, id) = exchange(&p, prj, "Which seal should I use?", "For the pump, graphite packing will tolerate the heat.");
        exchange(&p, prj, "I own a pump and prefer cotton packing.", "Noted.");
        let span = Span::default().with_role(Some("assistant")).unwrap();
        let found = search(&p, OWNER, "pump packing", "", 1, span, Order::Best).unwrap();
        assert!(found.contains(&format!("{id}#2 [assistant;")) && found.contains(&format!("{id}#1 [user] Which seal")), "{found}");
        assert!(!found.contains("cotton"), "{found}");
        let ctl = crate::rt::Controls::new(crate::config::Mode::Plan);
        let found = recall_mode(&p, &ctl, "What did you recommend for the seal?", RecallMode::Lexical, false).unwrap();
        assert!(found.contains("graphite") && found.contains("Which seal") && !found.contains("cotton"), "{found}");
    }

    #[test]
    fn a_matching_sentence_can_supply_a_passage_buried_in_a_reply() {
        let home = Home::new();
        let p = home.workspace("repo");
        let db = open(&p).unwrap();
        let prj = project(&db, &p).unwrap();
        let passage = "Graphite packing tolerates the sustained heat in the pump.";
        let intro = "First collect the manufacturer's drawings and the maintenance records. ".repeat(10);
        let (_, id) = exchange(&p, prj, "How can I stop the leak?", &format!("{intro}{passage}"));
        let span = Span::default().with_role(Some("assistant")).unwrap();
        let blob: Vec<u8> = [[1.0_f32, 0.0]].into_iter()
            .chain((0..10).map(|_| [1.0, 0.0])).chain([[0.0, 1.0]])
            .flatten().flat_map(f32::to_le_bytes).collect();
        db.execute("INSERT INTO embeddings SELECT id,'m',?2 FROM events WHERE session=?1 AND seq=2", params![id, blob]).unwrap();
        let hits = vectors(&db, OWNER, Some(prj), None, "m", &[0., 1.], span).unwrap();
        let found = show(&db, OWNER, Some(prj), "Which gasket did you suggest for high temperatures?", RecallMode::Hybrid, &hits, span).unwrap();
        assert!(found.contains(&format!("{id}#2 [assistant;")) && found.contains(passage), "{found}");
        assert!(found.contains(&format!("{id}#1 [user]")) && found.contains("How can I stop the leak?"), "{found}");
    }

    #[test]
    fn the_fast_dot_product_is_the_plain_one() {
        for n in [1, 7, 8, 9, 384, 1027] {
            let q: Vec<f32> = (0..n).map(|k| ((k * 31 % 17) as f32 - 8.0) / 9.0).collect();
            let v: Vec<f32> = (0..n).map(|k| ((k * 13 % 11) as f32 - 5.0) / 7.0).collect();
            let bytes: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
            let plain: f32 = v.iter().zip(&q).map(|(a, b)| a * b).sum();
            assert!((dot(&bytes, &q) - plain).abs() < 1e-3, "{n}");
        }
    }

    #[test]
    fn a_snippet_finds_its_place_after_letters_that_lowercase_longer() {
        let text = format!("{} the zircon gasket held. {}", "İ".repeat(400), "and then more words ".repeat(40));
        let shown = snippet(&text, "zircon", 200);
        assert!(shown.contains("zircon"), "{shown}");
    }

    #[test]
    fn a_matching_sentence_can_supply_a_passage_buried_in_what_the_user_said() {
        let home = Home::new();
        let p = home.workspace("repo");
        let db = open(&p).unwrap();
        let prj = project(&db, &p).unwrap();
        let passage = "Graphite packing tolerates the sustained temperature in the pump.";
        let intro = "First I collected the manufacturer's drawings and the maintenance records. ".repeat(10);
        let (_, id) = exchange(&p, prj, &format!("{intro}{passage}"), "Noted.");
        let blob: Vec<u8> = [[1.0_f32, 0.0]].into_iter()
            .chain((0..10).map(|_| [1.0, 0.0])).chain([[0.0, 1.0]])
            .flatten().flat_map(f32::to_le_bytes).collect();
        db.execute("INSERT INTO embeddings SELECT id,'m',?2 FROM events WHERE session=?1 AND seq=1", params![id, blob]).unwrap();
        let hits = vectors(&db, OWNER, Some(prj), None, "m", &[0., 1.], Span::default()).unwrap();
        let found = show(&db, OWNER, Some(prj), "Which seal did I pick?", RecallMode::Hybrid, &hits, Span::default()).unwrap();
        assert!(found.contains(&format!("{id}#1 [user")) && found.contains(passage), "{found}");
    }

    #[test]
    fn a_message_is_as_close_as_its_closest_sentence() {
        let home = Home::new();
        let p = home.workspace("repo");
        let db = open(&p).unwrap();
        let prj = project(&db, &p).unwrap();
        let (_, s) = exchange(&p, prj, "Planning a trip. By the way, I went to the museum.", "Nice.");
        let event: i64 = db.query_row("SELECT id FROM events WHERE session=?1 AND seq=1", [s], |r| r.get(0)).unwrap();
        let blob = |vectors: &[[f32; 2]]| vectors.iter().flatten().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        let found = || vectors(&db, OWNER, Some(prj), None, "m", &[0., 1.], Span::default()).unwrap().iter().map(|h| h.event).collect::<Vec<_>>();
        // The whole points away from the query.
        db.execute("INSERT INTO embeddings VALUES(?1,'m',?2)", params![event, blob(&[[1., 0.]])]).unwrap();
        assert!(found().is_empty());
        // Its second sentence points the query's way.
        db.execute("UPDATE embeddings SET vector=?1 WHERE event=?2", params![blob(&[[1., 0.], [0., 1.]]), event]).unwrap();
        assert_eq!(found(), [event]);
        // A row that isn't whole vectors is left out.
        db.execute("UPDATE embeddings SET vector=?1 WHERE event=?2", params![vec![0u8; 12], event]).unwrap();
        assert!(found().is_empty());
    }
}

