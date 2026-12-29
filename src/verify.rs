//! The project's own check: a line like ``Check: `cargo test` `` in its
//! AGENTS.md or CLAUDE.md. When the agent says it's done after editing files,
//! the harness runs it, has the agent fix what fails, and reports how it ended.
use crate::hooks;
use crate::llm::{Ev, Turn};
use crate::rt::{lock, Controls, Runtime};
use crate::shell;
use crate::tools::{self, ToolCtx, ToolResult};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
/// How often the agent may try to fix what fails, per message.
const MAX_FIXES: usize = 3;
/// Other rooms wait for this one, so it can't take forever.
const TIMEOUT_SECS: u64 = 300;

#[derive(Clone, Debug, PartialEq)]
struct Check {
    /// Where it's set, and where it runs.
    dir: PathBuf,
    command: String,
}

enum Outcome {
    Passed,
    Failed,
    /// It took too long, or the user stopped it.
    Unfinished,
    /// Refused, declined, or it couldn't start.
    NotRun,
}

struct Ran {
    check: Check,
    outcome: Outcome,
    /// One short line: how long it took, or why it didn't run.
    detail: String,
}

/// What one message led to.
#[derive(Default)]
pub struct Checks {
    /// The agent changed something. Files edited before, in a turn that was cut
    /// off or stopped, only count from then on.
    changed: bool,
    /// How the checks ended. Emptied when something changes, since they have to run again.
    ran: Vec<Ran>,
    fixes: usize,
    /// Code files written since the agent last ran a command that isn't only a look.
    untried: Vec<PathBuf>,
}

impl Checks {
    /// The agent used a tool.
    pub fn saw(&mut self, rt: &Runtime, ctl: &Controls, name: &str, args: &Value, r: &ToolResult) {
        let path = |k: &str| args[k].as_str().and_then(|p| rt.jail.resolve(p).ok());
        match name {
            "write_file" | "edit_file" if r.ok && r.summary != "unchanged" => {
                let Some(p) = path("path").filter(|p| !p.starts_with(&rt.paths.state)) else { return };
                self.change();
                // Words are read, not run.
                if !p.extension().is_some_and(|e| ["md", "txt", "rst"].iter().any(|d| e.eq_ignore_ascii_case(d))) && !self.untried.contains(&p) {
                    self.untried.push(p.clone());
                }
                let mut edited = lock(&ctl.unchecked);
                if !edited.contains(&p) {
                    edited.push(p);
                }
            }
            "shell" => {
                let command = args["command"].as_str().unwrap_or_default().trim();
                if shell::assess(command).read_only {
                    return;
                }
                self.change();
                self.untried.clear();
                // The agent may have run the check itself.
                if r.ok {
                    let dir = path("workdir").unwrap_or_else(|| rt.paths.root.clone());
                    self.ran.push(Ran::new(Check { dir, command: command.into() }, r));
                }
            }
            "plugin" => self.change(),
            _ => {}
        }
    }

    fn change(&mut self) {
        self.changed = true;
        self.ran.clear();
    }

    fn wanted(&self, t: &Turn) -> Vec<Check> {
        if self.changed { wanted(&t.rt, &t.ctl) } else { vec![] }
    }

    /// Code that the agent changed and then didn't run anything for, where
    /// the project has no check of its own to run.
    pub fn untried(&self, t: &Turn) -> Vec<String> {
        if self.untried.is_empty() || !self.wanted(t).is_empty() {
            return vec![];
        }
        self.untried.iter().map(|p| t.rt.jail.rel(p)).collect()
    }

    /// The turn is over, and the user was told how the checks ended.
    pub fn over(&self, ctl: &Controls) {
        if self.changed {
            lock(&ctl.unchecked).clear();
        }
    }

    /// The agent says it's done: run what hasn't run since the last change.
    /// What to tell the agent if it has to go on, or why the turn ends here.
    pub fn run(&mut self, t: &Turn, may_fix: bool) -> Result<Option<String>, String> {
        let mut failed = String::new();
        for check in self.wanted(t) {
            if self.ran.iter().any(|r| r.check == check) {
                continue;
            }
            let (result, stop) = execute(t, &check);
            let ran = Ran::new(check, &result);
            if matches!(ran.outcome, Outcome::Failed) {
                failed += &format!("\n{}\n", result.content.replace("system-reminder", "system reminder"));
            }
            self.ran.push(ran);
            if t.ctl.cancelled() {
                return Err("cancelled".into());
            }
            if let Some(why) = stop {
                return Err(why);
            }
        }
        if failed.is_empty() || !may_fix || self.fixes >= MAX_FIXES {
            return Ok(None);
        }
        self.fixes += 1;
        Ok(Some(format!(
            "<system-reminder>\nYou aren't done yet: your changes don't pass this project's check.\n{failed}\n\
Fix the cause. Don't weaken the tests or the check to get there. It runs again when you're done (try {} of {MAX_FIXES}). If you can't fix it, say why and change nothing more. Then give your whole report again, because the user only reads the last one.\n</system-reminder>",
            self.fixes
        )))
    }

    /// How the checks ended, for the user.
    pub fn report(&self, t: &Turn) -> Option<String> {
        let lines: Vec<String> = self.wanted(t).iter().filter_map(|c| self.ran.iter().find(|r| r.check == *c)).map(|r| {
            let (what, detail) = (label(&t.rt, &r.check, "`"), &r.detail);
            match r.outcome {
                Outcome::Passed => format!("✅ {what} passed ({detail})"),
                Outcome::Failed if self.fixes == 0 => format!("❌ {what} fails ({detail})"),
                Outcome::Failed => format!("❌ {what} still fails after {} ({detail})", if self.fixes == 1 { "1 try to fix it".into() } else { format!("{} tries to fix it", self.fixes) }),
                Outcome::Unfinished => format!("⚠️ {what} didn't finish ({detail})"),
                Outcome::NotRun => format!("⚠️ {what} wasn't run: {detail}"),
            }
        }).collect();
        (!lines.is_empty()).then(|| lines.join("\n\n"))
    }
}

impl Ran {
    /// From what the shell tool returned.
    fn new(check: Check, r: &ToolResult) -> Ran {
        let s = r.summary.as_str();
        let outcome = if r.ok {
            Outcome::Passed
        } else if s.starts_with("exit ") || s.starts_with("killed by") {
            Outcome::Failed
        } else if s.starts_with("timed out") || s.starts_with("cancelled") {
            Outcome::Unfinished
        } else {
            Outcome::NotRun
        };
        Ran { check, outcome, detail: s.trim_start_matches("exit 0 · ").to_string() }
    }
}

fn label(rt: &Runtime, c: &Check, quote: &str) -> String {
    let place = if c.dir == rt.paths.root { String::new() } else { format!(" in {quote}{}{quote}", rt.jail.rel(&c.dir)) };
    format!("{quote}{}{quote}{place}", c.command)
}

/// Run it like any command of the agent's: same approvals, sandbox and hooks.
fn execute(t: &Turn, c: &Check) -> (ToolResult, Option<String>) {
    let id = format!("check-{}", t.ctl.next_seq());
    let _ = t.tx.send(Ev::ToolStart { id: id.clone(), verb: "Check".into(), detail: label(&t.rt, c, ""), depth: 0 });
    let ctx = ToolCtx { rt: &t.rt, cfg: &t.cfg, ctl: &t.ctl, tx: &t.tx, call_id: &id, depth: 0, interactive: t.interactive, plugins: &t.plugins };
    let args = json!({"command": c.command, "workdir": c.dir, "timeout": TIMEOUT_SECS});
    let (result, stop) = hooks::around(t, &ctx, "shell", &args, || tools::execute(&ctx, "shell", &args));
    let _ = t.tx.send(Ev::ToolEnd { id, ok: result.ok, summary: result.summary.clone(), diff: vec![] });
    (result, stop)
}

/// The checks that the edited files need, for people.
pub fn pending(rt: &Runtime, ctl: &Controls) -> Vec<String> {
    wanted(rt, ctl).iter().map(|c| label(rt, c, "`")).collect()
}

/// Is this command one of those checks? Then it's fine to run it again.
pub fn is_check(rt: &Runtime, ctl: &Controls, command: &str) -> bool {
    wanted(rt, ctl).iter().any(|c| c.command == command)
}

/// The checks for the edited files: for each, the nearest one above it.
fn wanted(rt: &Runtime, ctl: &Controls) -> Vec<Check> {
    let mut checks = vec![];
    for file in lock(&ctl.unchecked).clone() {
        let above = file.ancestors().skip(1).take_while(|d| d.starts_with(&rt.paths.root));
        let found = above.flat_map(|dir| FILES.map(|f| (dir, dir.join(f)))).find_map(|(dir, f)| Some(Check { dir: dir.into(), command: check_line(&before(rt, ctl, &f)?)? }));
        checks.extend(found.filter(|c| !checks.contains(c)));
    }
    checks
}

/// A file as it was before the agent edited it, so that it can't pick its own check.
fn before(rt: &Runtime, ctl: &Controls, path: &Path) -> Option<String> {
    let path = rt.jail.resolve(path.to_str()?).ok()?;
    match lock(&ctl.checkpoints).original(&path) {
        Some(bytes) => String::from_utf8(bytes?).ok(),
        None => std::fs::read_to_string(path).ok(),
    }
}

/// The command in the first line that is just ``Check: `command` ``.
fn check_line(text: &str) -> Option<String> {
    let mut fenced = false;
    text.lines().find_map(|line| {
        let line = line.trim();
        fenced ^= line.starts_with("```");
        let rest = line.trim_start_matches(['-', '*', ' ']).strip_prefix("Check:").filter(|_| !fenced)?;
        let command = rest.trim_start_matches(['*', ' ']).strip_prefix('`')?.strip_suffix('`')?.trim();
        (!command.is_empty() && !command.contains('`')).then(|| command.to_string())
    })
}

#[cfg(test)]
// Its tests run sh scripts, so on Windows most of these go unused.
#[cfg_attr(windows, allow(dead_code, unused_imports))]
mod tests {
    use super::*;
    use crate::config::{AiConfig, Mode};
    use crate::conv::Conversation;
    use crate::hooks::tests::{say as say_declining, say_approving};
    use std::sync::Arc;

    /// A project whose check wants "good" in `a.txt`, and counts how often it runs.
    fn project(tag: &str) -> (Conversation, PathBuf) {
        let (rt, _, base) = tools::tests::test_rt(tag);
        std::fs::write(rt.paths.root.join("AGENTS.md"), "# Rules\n\n- **Check:** `sh check.sh`\n").unwrap();
        std::fs::write(rt.paths.root.join("check.sh"), "echo run >> runs; grep -q good a.txt || { echo want good; exit 1; }").unwrap();
        let cfg = AiConfig { model: "m".into(), run_commands: true, max_steps: 20, timeout_secs: 20, ..AiConfig::default() };
        let c = Conversation::new(cfg, Arc::new(rt), Mode::Auto);
        c.ctl.user_answers.store(true, std::sync::atomic::Ordering::Relaxed);
        (c, base)
    }

    fn say(c: &mut Conversation, text: &str, replies: Vec<Value>) -> (Vec<String>, Vec<String>, Option<String>) {
        say_approving(c, text, replies, |a| a.title == "Run this command?")
    }

    fn runs(c: &Conversation) -> usize {
        std::fs::read_to_string(c.rt.paths.root.join("runs")).unwrap_or_default().lines().count()
    }

    fn write(path: &str, content: &str) -> Value {
        json!({"tool": "write_file", "args": {"path": path, "content": content}})
    }

    fn shell(command: &str) -> Value {
        json!({"tool": "shell", "args": {"command": command}})
    }

    fn report(shown: &[String]) -> &str {
        shown.iter().find(|s| ["✅", "❌", "⚠️"].iter().any(|e| s.starts_with(e))).map_or("", String::as_str)
    }

    #[test]
    fn finds_the_check() {
        let found = |t: &str| check_line(t);
        assert_eq!(found("Check: `a b`").as_deref(), Some("a b"));
        assert_eq!(found("x\n - **Check:** `a`\nCheck: `b`").as_deref(), Some("a"));
        assert_eq!(found("Check: run the tests\nCheck: `a` is nice\nCheck: ``\nMy Check: `a`"), None);
        assert_eq!(found("```\nCheck: `a`\n```\nCheck: `b`").as_deref(), Some("b"), "an example isn't it");
    }

    #[cfg(unix)] // the checks are sh scripts
    #[test]
    fn fixes_what_fails() {
        let (mut c, base) = project("check-fix");
        let (sent, shown, error) = say(&mut c, "go", vec![write("a.txt", "bad"), "done".into(), write("a.txt", "good"), "fixed".into()]);
        assert_eq!(error, None);
        assert!(sent.iter().any(|m| m.contains("don't pass") && m.contains("want good") && m.contains("try 1 of 3")), "{sent:?}");
        assert!(report(&shown).starts_with("✅ `sh check.sh` passed ("), "{shown:?}");
        assert_eq!((runs(&c), c.msgs.last().unwrap()["content"].as_str()), (2, Some("fixed")), "the agent's words stay its own");
        // The agent hears how it ended. Nothing was edited, so nothing runs.
        let (sent, shown, _) = say(&mut c, "thanks", vec!["ok".into()]);
        assert!(sent.last().unwrap().contains("✅ `sh check.sh` passed") && report(&shown).is_empty(), "{sent:?}");
        assert_eq!(runs(&c), 2);
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(unix)] // the checks are sh scripts
    #[test]
    fn gives_up_in_time() {
        let (mut c, base) = project("check-up");
        // It keeps failing.
        let tries = (0..4).flat_map(|i| [write("a.txt", &format!("bad {i}")), "done".into()]).collect();
        let (_, shown, error) = say(&mut c, "go", tries);
        assert_eq!((error, runs(&c)), (None, 4));
        assert!(report(&shown).starts_with("❌ `sh check.sh` still fails after 3 tries to fix it (exit 1"), "{shown:?}");
        // The agent changes nothing more.
        let (_, shown, _) = say(&mut c, "go", vec![write("a.txt", "worse"), "done".into(), "I can't".into()]);
        assert_eq!(runs(&c), 5);
        assert!(report(&shown).starts_with("❌ `sh check.sh` still fails after 1 try"), "{shown:?}");
        // It's fixed with a command, which counts as a change.
        let (_, shown, _) = say(&mut c, "go", vec![write("a.txt", "bad"), "done".into(), shell("sh -c 'echo good > a.txt'"), "fixed".into()]);
        assert!(report(&shown).starts_with("✅"), "{shown:?}");
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(unix)] // the checks are sh scripts
    #[test]
    fn runs_only_when_it_should() {
        let (mut c, base) = project("check-when");
        // The agent already ran it, after its last change.
        let (_, shown, _) = say(&mut c, "go", vec![write("a.txt", "good"), shell("sh check.sh"), shell("ls"), "done".into()]);
        assert!(report(&shown).starts_with("✅") && runs(&c) == 1, "{shown:?}");
        let (_, shown, _) = say(&mut c, "go", vec![shell("sh check.sh"), write("a.txt", "good too"), "done".into()]);
        assert!(report(&shown).starts_with("✅") && runs(&c) == 3, "{shown:?}");
        // Its own notes are no reason to, nor is an edit that failed.
        let notes = c.rt.paths.scratch().join("n").display().to_string();
        let (_, shown, _) = say(&mut c, "go", vec![write(&notes, "x"), write("../out", "x"), "done".into()]);
        assert!(report(&shown).is_empty() && runs(&c) == 3, "{shown:?}");
        // The agent can't pick another check for what it's doing now.
        let edit = json!({"tool": "edit_file", "args": {"path": "AGENTS.md", "old_string": "sh check.sh", "new_string": "true"}});
        let (_, shown, _) = say(&mut c, "go", vec![edit, write("a.txt", "good again"), "done".into()]);
        assert!(report(&shown).starts_with("✅ `sh check.sh`") && runs(&c) == 4, "{shown:?}");
        // The user says no.
        std::fs::write(c.rt.paths.root.join("AGENTS.md"), "Check: `sh check.sh`").unwrap();
        let (_, shown, _) = say_declining(&mut c, "go", vec![write("a.txt", "good, still"), "done".into()]);
        assert!(shown.iter().any(|s| s.starts_with("asked:")) && report(&shown).starts_with("⚠️ `sh check.sh` wasn't run: the user declined"), "{shown:?}");
        assert_eq!(runs(&c), 4);
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(unix)] // the checks are sh scripts
    #[test]
    fn remembers_what_was_edited_before_a_stop() {
        let (mut c, base) = project("check-later");
        std::fs::write(c.rt.paths.root.join("wait.sh"), "echo x > waiting; sleep 60").unwrap();
        let (ctl, waiting) = (c.ctl.clone(), c.rt.paths.root.join("waiting"));
        std::thread::spawn(move || {
            while !waiting.exists() {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            ctl.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let (_, _, error) = say(&mut c, "go", vec![write("a.txt", "good"), shell("sh wait.sh")]);
        assert_eq!((error.as_deref(), runs(&c)), (Some("cancelled"), 0));
        // Not for something else entirely, only when the agent works on.
        let (_, shown, _) = say(&mut c, "what's the weather?", vec!["sunny".into()]);
        assert!(report(&shown).is_empty() && runs(&c) == 0, "{shown:?}");
        let (_, shown, _) = say(&mut c, "go on", vec![shell("sh -c true"), "done".into()]);
        assert!(report(&shown).starts_with("✅") && runs(&c) == 1, "{shown:?}");
        let (_, shown, _) = say(&mut c, "and?", vec![shell("sh -c true"), "done".into()]);
        assert!(report(&shown).is_empty(), "once is enough: {shown:?}");
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(unix)] // the checks are sh scripts
    #[test]
    fn can_be_stopped() {
        let (mut c, base) = project("check-stop");
        std::fs::write(c.rt.paths.root.join("check.sh"), "echo run >> runs; sleep 60").unwrap();
        let (ctl, runs) = (c.ctl.clone(), c.rt.paths.root.join("runs"));
        std::thread::spawn(move || {
            while !runs.exists() {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            ctl.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let (_, shown, error) = say(&mut c, "go", vec![write("a.txt", "good"), "done".into()]);
        assert_eq!(error.as_deref(), Some("cancelled"));
        assert_eq!(report(&shown), "⚠️ `sh check.sh` didn't finish (cancelled)", "{shown:?}");
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(unix)] // the checks are sh scripts
    #[test]
    fn each_project_has_its_own() {
        let (mut c, base) = project("check-near");
        for (dir, check) in [("p/one", "sh -c 'exit 3'"), ("p/two", "sh -c 'pwd | grep -q two$'"), ("p/none", "")] {
            let dir = c.rt.paths.root.join(dir);
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(dir.join("AGENTS.md"), "Nothing here").unwrap();
            std::fs::write(dir.join("CLAUDE.md"), if check.is_empty() { String::new() } else { format!("Check: `{check}`") }).unwrap();
        }
        std::fs::write(c.rt.paths.root.join("a.txt"), "good").unwrap();
        let (_, shown, _) = say(&mut c, "go", vec![write("p/one/src/x", "x"), write("p/two/y", "y"), write("p/none/z", "z"), "done".into(), "can't".into()]);
        let all: Vec<&str> = report(&shown).split("\n\n").collect();
        assert!(all[0].starts_with("❌ `sh -c 'exit 3'` in `p/one` still fails after 1 try"), "{all:?}");
        assert!(all[1].starts_with("✅ `sh -c 'pwd | grep -q two$'` in `p/two` passed"), "{all:?}");
        assert!(all[2].starts_with("✅ `sh check.sh` passed") && all.len() == 3, "{all:?}");
        let _ = std::fs::remove_dir_all(base);
    }
}
