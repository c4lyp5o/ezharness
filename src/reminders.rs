//! Reminders that the owner asks for in their private chat. The gateway sends
//! them when they're due. Unlike a scheduled digest, one that is late still goes out.
use crate::jobs::{self, Destination, Whose};
use crate::paths::Paths;
use crate::session::{self, local};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const MOST: usize = 50;
const DAY: i64 = 86_400;
/// One that can't be delivered for this long is given up.
const GIVE_UP: i64 = 7 * DAY;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Every {
    Day,
    Weekday,
    Week,
}

impl Every {
    pub fn parse(s: &str) -> Result<Option<Self>, String> {
        match s.trim() {
            "" | "once" | "none" | "never" => Ok(None),
            "daily" => Ok(Some(Self::Day)),
            "weekdays" => Ok(Some(Self::Weekday)),
            "weekly" => Ok(Some(Self::Week)),
            _ => Err("`repeat` is daily, weekdays or weekly".into()),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Day => "every day",
            Self::Weekday => "every weekday",
            Self::Week => "every week",
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Reminder {
    pub id: u64,
    pub destination: Destination,
    text: String,
    pub due: i64,
    every: Option<Every>,
}

impl Reminder {
    /// Moves on to the next time after `now`. False if there's none.
    fn advance(&mut self, now: i64) -> bool {
        let Some(every) = self.every else { return false };
        self.due = next(every, self.due, now);
        true
    }

    /// What it says when it's sent.
    pub fn message(&self, now: i64) -> String {
        let late = match now - self.due {
            ..120 => String::new(),
            late => format!("\n\n_Late: it was for {}._", if late < DAY / 2 { clock(self.due) } else { when(self.due) }),
        };
        format!("⏰ **Reminder:** {}{late}", self.text)
    }

    fn line(&self) -> String {
        let every = self.every.map(|e| format!(", {}", e.label())).unwrap_or_default();
        format!("r{} · {}{every} · {}", self.id, when(self.due), self.text)
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Reminders {
    next_id: u64,
    reminders: Vec<Reminder>,
}

fn file(p: &Paths) -> Result<PathBuf, String> {
    jobs::file(p, "reminders")
}

fn clock(at: i64) -> String {
    let t = local(at as u64);
    format!("{:02}:{:02}", t.hour, t.min)
}

pub fn when(at: i64) -> String {
    format!("{} at {}", session::fmt_date_long(at as u64), clock(at))
}

/// The given time, this many days after the day of `now`, where the user lives.
fn on_day(now: i64, days: i32, hour: i32, min: i32) -> i64 {
    let t = local(now as u64);
    at_date(t.year, t.month as i32, t.day as i32 + days, hour, min)
}

fn at_date(year: i32, month: i32, day: i32, hour: i32, min: i32) -> i64 {
    // SAFETY: libc::tm is a plain C struct. mktime normalizes local calendar time.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    (tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_isdst) = (year - 1900, month - 1, day, hour, min, -1);
    // SAFETY: the pointer is valid for the call.
    unsafe { crate::os::mktime(&mut tm) }
}

fn weekend(at: i64) -> bool {
    matches!(local(at as u64).wday, 0 | 6)
}

fn next(every: Every, due: i64, now: i64) -> i64 {
    let t = local(due as u64);
    let step = if every == Every::Week { 7 } else { 1 };
    // Straight to about now, however long it was off.
    let behind = ((now - due).max(0) / DAY / i64::from(step)) as i32 * step;
    (0..).map(|n| on_day(due, behind + n * step, t.hour as i32, t.min as i32))
        .find(|&at| at > now && at > due && !(every == Every::Weekday && weekend(at)))
        .expect("there's always a later day")
}

const DAYS: [&str; 7] = ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];

/// `15:30` (the next time it's that), `tomorrow 09:00`, `friday 09:00` or `2026-12-31 09:00`.
pub fn parse_at(at: &str, now: i64) -> Result<i64, String> {
    let bad = || "`at` is a 24-hour time like 15:30, with a day before it if needed: today, tomorrow, friday or 2026-12-31".to_string();
    let lower = at.to_lowercase();
    let mut words: Vec<&str> = lower.split_whitespace().collect();
    if let [both] = words[..]
        && let Some((date, time)) = both.split_once('t').filter(|(d, _)| d.starts_with(|c: char| c.is_ascii_digit()))
    {
        words = vec![date, time];
    }
    let (day, time) = match words[..] {
        [time] => (None, time),
        [day, time] => (Some(day), time),
        _ => return Err(bad()),
    };
    let mut parts = time.split(':').map(|n| n.parse::<i32>().ok());
    let (Some(Some(hour @ 0..=23)), Some(Some(min @ 0..=59))) = (parts.next(), parts.next()) else { return Err(bad()) };
    let due = match day {
        None => [0, 1].map(|d| on_day(now, d, hour, min)).into_iter().find(|&at| at > now).unwrap_or(now),
        Some("today") => on_day(now, 0, hour, min),
        Some("tomorrow") => on_day(now, 1, hour, min),
        Some(day) => {
            if let Some(n) = DAYS.iter().position(|d| day.len() >= 3 && d.starts_with(day)) {
                let ahead = (n as i32 - local(now as u64).wday as i32).rem_euclid(7);
                [ahead, ahead + 7].map(|d| on_day(now, d, hour, min)).into_iter().find(|&at| at > now).unwrap_or(now)
            } else {
                let date: Vec<i32> = day.split('-').filter_map(|n| n.parse().ok()).collect();
                let [y, m, d] = date[..] else { return Err(bad()) };
                let at = at_date(y, m, d, hour, min);
                let t = local(at.max(0) as u64);
                if at <= 0 || (t.year, t.month as i32, t.day as i32) != (y, m, d) {
                    return Err(bad());
                }
                at
            }
        }
    };
    check(due, now)
}

/// It must be in the future, and not too far.
pub fn check(due: i64, now: i64) -> Result<i64, String> {
    if due <= now {
        return Err(format!("that has passed: it's {} now", when(now)));
    }
    if due - now > 2 * 366 * DAY {
        return Err("that's more than two years away".into());
    }
    Ok(due)
}

/// Sets one. Returns what to tell the user.
pub fn add(p: &Paths, destination: Destination, text: &str, mut due: i64, every: Option<Every>, now: i64) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > 500 {
        return Err("`text` is what to remind them of, in up to 500 characters".into());
    }
    if every == Some(Every::Weekday) && weekend(due) {
        due = next(Every::Weekday, due, now);
    }
    let new = jobs::update(&file(p)?, |all: &mut Reminders| {
        if all.reminders.len() >= MOST {
            return Err(format!("there are {MOST} reminders already; cancel one first"));
        }
        all.next_id += 1;
        let new = Reminder { id: all.next_id, destination, text: text.into(), due, every };
        all.reminders.push(new.clone());
        Ok((new, true))
    })?;
    let left = (due - now + 30) / 60;
    let left = match left {
        ..60 => crate::gateway::plural(left.max(1) as usize, "minute"),
        60..2880 => format!("about {}", crate::gateway::plural(((left + 30) / 60) as usize, "hour")),
        _ => crate::gateway::plural(((left + 720) / 1440) as usize, "day"),
    };
    let every = every.map(|e| format!(", then {}", e.label())).unwrap_or_default();
    Ok(format!("Set: reminder r{}, {} (in {left}){every}.", new.id, when(due)))
}

pub fn list<'a>(p: &Paths, whose: impl Into<Whose<'a>>) -> Result<Vec<String>, String> {
    let whose = whose.into();
    jobs::update(&file(p)?, |all: &mut Reminders| {
        let mut mine: Vec<_> = all.reminders.iter().filter(|r| whose.has(&r.destination)).collect();
        mine.sort_by_key(|r| r.due);
        Ok((mine.into_iter().map(|r| r.line() + if whose.elsewhere(&r.destination) { " (in another room)" } else { "" }).collect(), false))
    })
}

/// `r3` is a reminder's, and plain `3` a job's.
pub fn id(arg: &str) -> Option<u64> {
    arg.trim().trim_start_matches('#').strip_prefix(['r', 'R'])?.parse().ok()
}

/// Have one of this owner's reminders, or all of them, come in this chat.
/// Returns the numbers of those that didn't yet.
pub fn move_to(p: &Paths, id: Option<u64>, to: &Destination) -> Result<Vec<u64>, String> {
    jobs::update(&file(p)?, |all: &mut Reminders| {
        let mut mine = all.reminders.iter_mut().filter(|r| id.is_none_or(|id| r.id == id) && Whose::Owner(to).has(&r.destination)).peekable();
        if let (Some(id), None) = (id, mine.peek()) {
            return Err(format!("there's no reminder r{id} here"));
        }
        let moved: Vec<_> = mine.filter(|r| r.destination != *to).map(|r| { r.destination = to.clone(); r.id }).collect();
        let changed = !moved.is_empty();
        Ok((moved, changed))
    })
}

pub fn cancel<'a>(p: &Paths, id: u64, whose: impl Into<Whose<'a>>) -> Result<String, String> {
    let whose = whose.into();
    jobs::update(&file(p)?, |all: &mut Reminders| {
        let found = all.reminders.iter().position(|r| r.id == id && whose.has(&r.destination));
        let gone = all.reminders.remove(found.ok_or_else(|| format!("there's no reminder r{id} here"))?);
        Ok((format!("Cancelled reminder r{id}: {}", gone.text), true))
    })
}

/// Those that are due now for this account.
pub fn due(p: &Paths, account: &str, allow: &[String], now: i64) -> Result<Vec<Reminder>, String> {
    jobs::update(&file(p)?, |all: &mut Reminders| {
        let mut changed = false;
        all.reminders.retain_mut(|r| {
            let late = now - r.due >= GIVE_UP;
            changed |= late;
            !late || r.advance(now)
        });
        let due: Vec<_> = all.reminders.iter()
            .filter(|r| r.due <= now && r.destination.account == account && allow.contains(&r.destination.owner))
            .cloned().collect();
        Ok((due, changed))
    })
}

/// It was delivered: done, or on to the next time.
pub fn sent(p: &Paths, id: u64, due: i64, now: i64) -> Result<(), String> {
    jobs::update(&file(p)?, |all: &mut Reminders| {
        all.reminders.retain_mut(|r| r.id != id || r.due != due || r.advance(now));
        Ok(((), true))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i32, m: i32, d: i32, h: i32, min: i32) -> i64 {
        at_date(y, m, d, h, min)
    }

    #[test]
    fn times_are_the_users_own() {
        let now = at(2026, 12, 11, 8, 11); // a Friday
        for (text, want) in [
            ("8:15", at(2026, 12, 11, 8, 15)),
            ("08:00", at(2026, 12, 12, 8, 0)),
            ("today 23:59", at(2026, 12, 11, 23, 59)),
            ("Tomorrow 07:00", at(2026, 12, 12, 7, 0)),
            ("friday 09:00", at(2026, 12, 11, 9, 0)),
            ("Fri 08:00", at(2026, 12, 18, 8, 0)),
            ("tuesday 09:00", at(2026, 12, 15, 9, 0)),
            ("thursday 09:00", at(2026, 12, 17, 9, 0)),
            ("2027-01-31 00:05", at(2027, 1, 31, 0, 5)),
            ("2026-12-11T08:15:00", at(2026, 12, 11, 8, 15)),
        ] {
            assert_eq!(parse_at(text, now), Ok(want), "{text}");
        }
        for bad in ["", "soon", "8", "25:00", "today 08:00", "2026-12-10 09:00", "2026-02-30 09:00", "2030-01-01 09:00", "someday 09:00"] {
            assert!(parse_at(bad, now).is_err(), "{bad}");
        }
        // The time stays, however long it was off.
        let due = at(2026, 12, 11, 7, 0);
        assert_eq!(next(Every::Day, due, now), at(2026, 12, 12, 7, 0));
        assert_eq!(next(Every::Weekday, due, now), at(2026, 12, 14, 7, 0));
        assert_eq!(next(Every::Week, due, at(2027, 1, 5, 12, 0)), at(2027, 1, 8, 7, 0));
        assert_eq!(next(Every::Day, due, at(2027, 1, 5, 6, 0)), at(2027, 1, 5, 7, 0));
    }

    fn left_due(p: &Paths) -> i64 {
        jobs::update(&file(p).unwrap(), |all: &mut Reminders| Ok((all.reminders[0].due, false))).unwrap()
    }

    #[test]
    fn they_stay_until_they_are_delivered() {
        let (rt, _, base) = crate::tools::tests::test_rt("reminders");
        let p = &rt.paths;
        let me = Destination { account: "@bot:x".into(), chat: "!a:x".into(), owner: "@me:x".into() };
        let allow = [me.owner.clone()];
        let now = at(2026, 12, 11, 8, 11);
        let said = add(p, me.clone(), "Go to the bank", now + 240, None, now).unwrap();
        assert_eq!(said, "Set: reminder r1, Friday, 11 Dec 2026 at 08:15 (in 4 minutes).");
        add(p, me.clone(), "Stand up", now + 300, Some(Every::Day), now).unwrap();
        assert!(add(p, me.clone(), " ", now + 300, None, now).is_err());
        assert!(due(p, "@bot:x", &allow, now).unwrap().is_empty());
        // Only to who asked, through the same account.
        let later = now + 400;
        assert!(due(p, "@other:x", &allow, later).unwrap().is_empty());
        assert!(due(p, "@bot:x", &[], later).unwrap().is_empty());
        let other = Destination { chat: "!b:x".into(), ..me.clone() };
        assert!(list(p, Some(&other)).unwrap().is_empty());
        assert!(cancel(p, 1, Some(&other)).is_err());

        let found = due(p, "@bot:x", &allow, later).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(due(p, "@bot:x", &allow, later).unwrap().len(), 2, "not delivered yet");
        assert_eq!(found[0].message(found[0].due + 5), "⏰ **Reminder:** Go to the bank");
        assert!(found[0].message(later).contains("Late: it was for 08:15."));
        for r in &found {
            sent(p, r.id, r.due, later).unwrap();
            sent(p, r.id, r.due, later).unwrap(); // told twice
        }
        let left = list(p, Some(&me)).unwrap();
        assert!(left.len() == 1 && left[0].starts_with("r2 · Saturday, 12 Dec 2026 at 08:16, every day"), "{left:?}");
        // After a week off, one that repeats goes on at its next time.
        let back = left_due(p) + 8 * DAY + 60;
        assert!(due(p, "@bot:x", &allow, back).unwrap().is_empty());
        assert_eq!(due(p, "@bot:x", &allow, back + DAY).unwrap().len(), 1);
        // One that can't be delivered doesn't stay forever.
        add(p, me.clone(), "Never", later + 60, None, later).unwrap();
        assert_eq!(due(p, "@bot:x", &allow, later + 20 * DAY).unwrap().len(), 0);
        assert_eq!(list(p, None).unwrap().len(), 1);
        cancel(p, id("R2").unwrap(), Some(&me)).unwrap();
        assert!(list(p, None).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(base);
    }
}
