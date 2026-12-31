//! Runtime state shared by the agent thread and the UI.
use crate::os::Real;
use crate::config::{Mode, Settings};
use crate::paths::Paths;
use crate::sandbox::{Jail, Sandbox};
use crate::session::Todo;
use crate::shell::ChildEnv;
use crate::soul::Soul;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

/// Everything that is fixed for the lifetime of the process (plus the soul,
/// which `/soul reload` can refresh, and the plugins).
pub struct Runtime {
    pub paths: Paths,
    pub jail: Jail,
    pub sandbox: Sandbox,
    pub soul: Mutex<Soul>,
    pub child_env: ChildEnv,
    pub settings: Settings,
    pub dotenv_files: Vec<PathBuf>,
    /// The enabled plugins. Each turn works with the ones enabled when it starts.
    pub plugins: crate::plugins::Registry,
    /// Things to tell the user at startup (ignored settings, plugins that are off).
    pub notices: Vec<String>,
}

impl Runtime {
    pub fn soul(&self) -> Soul {
        lock(&self.soul).clone()
    }
    pub fn reload_soul(&self) -> Soul {
        let s = crate::soul::load(&self.paths);
        *lock(&self.soul) = s.clone();
        s
    }
}

/// Lock a mutex, recovering from poisoning (a panicked tool thread must not
/// take the whole UI down with it).
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// What to say about a panic that was caught.
pub fn crash(p: &(dyn std::any::Any + Send)) -> String {
    let why = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default();
    format!("something went wrong in ezharness itself ({})", crate::session::clip(&why, 200))
}

/// Run `f`, but stop waiting for it when the user says stop. Then it's `None`,
/// and whatever comes of `f` is ignored.
pub fn unless_stopped<T: Send + 'static>(cancel: &AtomicBool, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    // What it asks the model still belongs to the same conversation.
    let session = crate::llm::ezllm::session();
    std::thread::spawn(move || {
        crate::llm::ezllm::enter(&session);
        let _ = tx.send(f());
    });
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(v) => return Some(v),
            Err(RecvTimeoutError::Timeout) if !cancel.load(Ordering::Relaxed) => {}
            Err(_) => return None,
        }
    }
}

/// Did something put a link at `p`, or on the way there? It can lead out of the
/// workspace. `p` had none when it was recorded.
fn has_link(p: &Path) -> bool {
    p.is_symlink() || p.parent().is_some_and(|d| d.real().is_ok_and(|real| real != d))
}

/// A message that came while the agent was busy.
#[derive(Clone, Debug, Default)]
pub struct Said {
    /// What the agent gets.
    pub text: String,
    /// What was typed, by whom, and its ID in the chat.
    pub typed: Option<String>,
    /// It was a voice note, so it may be misheard.
    pub spoken: bool,
    pub actor: Option<String>,
    pub id: Option<String>,
}

pub const FULL_ACCESS_WARNING: &str = "**Full access** turns off the sandbox, approvals, the safety check and the workspace limits. The agent can then read, change and delete anything your account can, run any command and reach any site, and nothing asks first. A mistake, or instructions hidden in a web page or file it reads, can do real damage. It lasts until you turn it off or ezharness restarts. It never applies while someone else is in the chat, or in plan mode.";

/// A file's mtime when its pages were read, and the line ranges shown.
pub type Pages = (SystemTime, Vec<(usize, usize)>);

/// Live, per-session controls. Cloning shares the same state.
#[derive(Clone, Default)]
pub struct Controls {
    pub cancel: Arc<AtomicBool>,
    mode: Arc<AtomicU8>,
    /// Messages the user typed while the agent was busy.
    pub inbox: Arc<Mutex<Vec<Said>>>,
    /// "Always allow" grants for this session (`edit`, `shell:cargo`, …).
    pub always: Arc<Mutex<HashSet<String>>>,
    /// The same, for this turn.
    pub turn: Arc<Mutex<HashSet<String>>>,
    pub todos: Arc<Mutex<Vec<Todo>>>,
    pub checkpoints: Arc<Mutex<Checkpoints>>,
    /// Files the agent has read (with their mtime then), so it never
    /// overwrites a file it hasn't seen or that changed under it.
    pub reads: Arc<Mutex<HashMap<PathBuf, SystemTime>>>,
    /// The lines seen of files read a page at a time, and their mtime then.
    /// A file counts as read once every line has been shown.
    pub pages: Arc<Mutex<HashMap<PathBuf, Pages>>>,
    pub session_id: Arc<Mutex<String>>,
    pub audience: Arc<Mutex<String>>,
    pub remote: bool,
    pub host_ui: bool,
    pub health_text: Arc<Mutex<String>>,
    pub admin_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// The private chat that reminders can be sent to.
    pub reminds: Arc<Mutex<Option<crate::jobs::Destination>>>,
    pub memory_project: Arc<Mutex<Option<i64>>>,
    pub memory_turn_project: Arc<Mutex<Option<i64>>>,
    pub original_text: Arc<Mutex<Option<String>>>,
    /// That was a voice note.
    pub spoken: Arc<AtomicBool>,
    /// A program gave it (`ezharness tell`), so nothing in it is the user's word.
    pub told: Arc<AtomicBool>,
    pub origin: Arc<Mutex<(Option<String>, Option<String>)>>,
    pub seq: Arc<AtomicUsize>,
    /// How the project's checks ended, for the agent's next turn.
    pub checked: Arc<Mutex<Option<String>>>,
    /// Files edited since the project's check last ran.
    pub unchecked: Arc<Mutex<Vec<PathBuf>>>,
    /// Tool calls that were cut off by a crash or a restart.
    pub cut_off: Arc<Mutex<Vec<serde_json::Value>>>,
    /// Saves each step of the running turn.
    pub journal: Arc<Mutex<Option<crate::journal::Journal>>>,
    /// What the safety check said in this turn.
    pub checks: Arc<Mutex<crate::checker::Answers>>,
    /// The user answers approvals in auto mode, not the safety check:
    /// with `--yes`, or a test that plays the user.
    pub user_answers: Arc<AtomicBool>,
    /// The owner turned on full access. Never saved: a restart turns it off.
    full: Arc<AtomicBool>,
}

impl Controls {
    pub fn new(mode: Mode) -> Self {
        let c = Controls::default();
        c.set_mode(mode);
        *lock(&c.audience) = crate::native_memory::OWNER.into();
        c
    }
    pub fn mode(&self) -> Mode {
        Mode::from_u8(self.mode.load(Ordering::Relaxed))
    }
    /// Auto mode for the owner, whose words the safety check goes by: it
    /// answers for them, and nothing waits. With others in the room, or with
    /// `user_answers`, the user answers.
    pub fn unattended(&self) -> bool {
        self.mode() == Mode::Auto && self.for_owner() && !self.user_answers.load(Ordering::Relaxed)
    }
    pub fn set_mode(&self, m: Mode) {
        self.mode.store(m.to_u8(), Ordering::Relaxed);
    }
    /// No sandbox, approvals, safety check or folder jail. Only for the owner
    /// with nobody else reading along, and plan mode stays read-only.
    pub fn full_access(&self) -> bool {
        self.full.load(Ordering::Relaxed) && self.for_owner() && self.mode() != Mode::Plan
    }
    /// Turned on, whether or not it applies right now.
    pub fn full_on(&self) -> bool {
        self.full.load(Ordering::Relaxed)
    }
    pub fn revoke_admin(&self) {
        self.admin_epoch.fetch_add(1, Ordering::SeqCst);
        lock(&self.always).remove("host_admin");
    }
    pub fn admin(&self) -> bool {
        lock(&self.always).contains("host_admin")
    }
    pub fn set_full(&self, on: bool) {
        self.revoke_admin();
        self.full.store(on, Ordering::Relaxed);
    }
    /// `/permissions` in the terminal, `!permissions` in chat (`cmd`). Full
    /// access takes a second step, after the warning.
    pub fn permissions(&self, args: &str, cmd: &str) -> String {
        let args = args.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
        match args.as_str() {
            "" if self.full_on() => format!("Full access is **on**{}. `{cmd} off` turns it off.", if self.mode() == Mode::Plan { ", but plan mode stays read-only" } else { "" }),
            "" if self.admin() => format!("Service and container starts, stops and restarts approved this session. `{cmd} off` revokes approval."),
            "" => format!("Full access is off: commands run in the sandbox, and approvals and the safety check work as usual. `{cmd} full` says what full access does."),
            "full" if self.full_on() => format!("Full access is already on. `{cmd} off` turns it off."),
            "full" => format!("Full access is still **off**.\n\n{FULL_ACCESS_WARNING}\n\nTo turn it on, send `{cmd} full yes`."),
            "full yes" => {
                self.set_full(true);
                let plan = if self.mode() == Mode::Plan { " Plan mode stays read-only: switch modes to use it." } else { "" };
                format!("Full access is **on**: no sandbox, approvals, safety check or workspace limits.{plan} It lasts until you send `{cmd} off` or ezharness restarts.")
            }
            "off" | "normal" | "default" => {
                self.set_full(false);
                "Full access is off: the sandbox, approvals, the safety check and the workspace limits are back.".into()
            }
            _ => format!("Use `{cmd}` to see it, `{cmd} full` to turn on full access, or `{cmd} off`."),
        }
    }
    /// What the agent may do without asking now, for `/status` and `!status`:
    /// full access, or what the user approved for the session and the turn.
    pub fn permissions_now(&self) -> String {
        let named = |set: &HashSet<String>| {
            let mut items: Vec<String> = set.iter().map(|key| match key.split_once(':') {
                None if key == "host_admin" => "service and container starts, stops and restarts".into(),
                None if key == "edit" => "edits".to_string(),
                Some(("shell", program)) => format!("`{program}` commands"),
                Some(("outside", program)) => format!("`{program}` commands outside the sandbox"),
                Some(("plugin", rest)) => format!("`{}`", rest.rsplit_once(':').map_or(rest, |(id, _)| id)),
                _ => format!("`{key}`"),
            }).collect();
            items.sort();
            items.join(", ")
        };
        let mut said = vec![if self.full_on() { "**full access**: no sandbox, approvals or safety check".to_string() } else { "sandboxed".to_string() }];
        let (always, turn) = (named(&lock(&self.always)), named(&lock(&self.turn)));
        if !always.is_empty() {
            said.push(format!("approved for this session: {always}"));
        }
        if !turn.is_empty() {
            said.push(format!("approved until this task is done: {turn}"));
        }
        if always.is_empty() && turn.is_empty() && !self.full_on() {
            said.push("nothing approved ahead".into());
        }
        said.join(" · ")
    }
    /// Nobody but the owner reads along.
    pub fn for_owner(&self) -> bool {
        lock(&self.audience).as_str() == crate::native_memory::OWNER
    }
    /// Did the user already say yes to this, for the session or this turn?
    pub fn granted(&self, key: &str) -> bool {
        lock(&self.always).contains(key) || lock(&self.turn).contains(key)
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    pub fn next_seq(&self) -> usize {
        self.seq.fetch_add(1, Ordering::Relaxed) + 1
    }
    /// Reset per-session state (new session / resume).
    pub fn reset_session(&self, id: &str, todos: Vec<Todo>) {
        *lock(&self.session_id) = id.to_string();
        *lock(&self.todos) = todos;
        self.revoke_admin();
        lock(&self.health_text).clear();
        lock(&self.always).clear();
        lock(&self.turn).clear();
        lock(&self.reads).clear();
        lock(&self.pages).clear();
        lock(&self.inbox).clear();
        *lock(&self.checked) = None;
        lock(&self.unchecked).clear();
        lock(&self.cut_off).clear();
        *lock(&self.journal) = None;
        *lock(&self.checks) = Default::default();
        *lock(&self.checkpoints) = Checkpoints::default();
    }
}

/// Snapshots of files before the agent changed them, grouped per user turn,
/// so `/undo` can roll a turn back.
#[derive(Default)]
pub struct Checkpoints {
    turns: Vec<Vec<(PathBuf, Option<Vec<u8>>)>>,
}

pub struct Undone {
    pub restored: Vec<PathBuf>,
    pub deleted: Vec<PathBuf>,
    pub failed: Vec<(PathBuf, String)>,
}

impl Checkpoints {
    pub fn begin_turn(&mut self) {
        if self.turns.last().is_some_and(|t| t.is_empty()) {
            return;
        }
        self.turns.push(Vec::new());
        if self.turns.len() > 100 {
            self.turns.remove(0);
        }
    }
    /// Remember `path`'s current content before its first change this turn.
    pub fn record(&mut self, path: &Path) {
        if self.turns.is_empty() {
            self.turns.push(Vec::new());
        }
        let cur = self.turns.last_mut().expect("turn");
        if cur.iter().any(|(p, _)| p == path) {
            return;
        }
        let orig = std::fs::read(path).ok();
        cur.push((path.to_path_buf(), orig));
    }
    /// What `path` was before this turn changed it, if it did. `None` inside: it didn't exist.
    pub fn original(&self, path: &Path) -> Option<Option<Vec<u8>>> {
        self.turns.last()?.iter().find(|(p, _)| p == path).map(|(_, o)| o.clone())
    }
    #[cfg(test)]
    pub fn can_undo(&self) -> bool {
        self.turns.iter().any(|t| !t.is_empty())
    }
    /// Restore every file the most recent turn with changes touched.
    pub fn undo(&mut self) -> Option<Undone> {
        while let Some(t) = self.turns.pop() {
            if t.is_empty() {
                continue;
            }
            let mut u = Undone { restored: vec![], deleted: vec![], failed: vec![] };
            for (p, orig) in t.into_iter().rev() {
                if has_link(&p) {
                    u.failed.push((p, "there is a link now, so it was left alone".into()));
                    continue;
                }
                let r = match &orig {
                    Some(bytes) => std::fs::write(&p, bytes).map(|_| u.restored.push(p.clone())),
                    None => match std::fs::remove_file(&p) {
                        Ok(()) => {
                            u.deleted.push(p.clone());
                            Ok(())
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Err(e) => Err(e),
                    },
                };
                if let Err(e) = r {
                    u.failed.push((p, e.to_string()));
                }
            }
            return Some(u);
        }
        None
    }
    pub fn touched(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = self.turns.iter().flatten().map(|(p, _)| p.clone()).collect();
        v.sort();
        v.dedup();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_that_can_be_stopped_stays_in_its_conversation() {
        use crate::llm::ezllm::{enter, session};
        enter("20261222-1");
        assert_eq!(unless_stopped(&AtomicBool::new(false), session).as_deref(), Some("20261222-1"));
    }

    #[test]
    fn the_permissions_say_what_needs_no_asking() {
        let ctl = Controls::new(Mode::Ask);
        assert_eq!(ctl.permissions_now(), "sandboxed · nothing approved ahead");
        lock(&ctl.always).extend(["edit".to_string(), "shell:git".into(), "plugin:weather/forecast:abc123".into()]);
        lock(&ctl.turn).insert("outside:docker".into());
        assert_eq!(ctl.permissions_now(), "sandboxed · approved for this session: `git` commands, `weather/forecast`, edits · approved until this task is done: `docker` commands outside the sandbox");
        ctl.set_full(true);
        assert!(ctl.permissions_now().starts_with("**full access**"));
    }
    #[test]
    fn undo_restores_and_deletes() {
        let d = std::env::temp_dir().real().unwrap().join(format!("ezh-ckpt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let a = d.join("a.txt");
        let b = d.join("b.txt");
        std::fs::write(&a, "original").unwrap();
        let mut c = Checkpoints::default();
        c.begin_turn();
        c.record(&a);
        std::fs::write(&a, "changed").unwrap();
        c.record(&a); // second record in the same turn keeps the first snapshot
        std::fs::write(&a, "changed twice").unwrap();
        c.record(&b);
        std::fs::write(&b, "new file").unwrap();
        c.begin_turn();
        assert!(c.can_undo());
        let u = c.undo().unwrap();
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "original");
        assert!(!b.exists());
        assert_eq!((u.restored.len(), u.deleted.len()), (1, 1));
        assert!(!c.can_undo());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn undo_does_not_follow_planted_links() {
        let d = std::env::temp_dir().real().unwrap().join(format!("ezh-undo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for dir in ["ws/sub", "outside"] {
            std::fs::create_dir_all(d.join(dir)).unwrap();
        }
        let (mine, also_mine) = (d.join("outside/a.txt"), d.join("outside/new.txt"));
        let mut c = Checkpoints::default();
        c.begin_turn();
        for f in ["ws/a.txt", "ws/sub/a.txt", "ws/sub/new.txt", "ws/fine.txt"] {
            if !f.contains("new") {
                std::fs::write(d.join(f), "before").unwrap();
            }
            c.record(&d.join(f));
            std::fs::write(d.join(f), "after").unwrap();
        }
        std::fs::write(&mine, "mine").unwrap();
        std::fs::write(&also_mine, "mine").unwrap();
        // What a command could do next: a link to a file, and one to a folder.
        std::fs::remove_file(d.join("ws/a.txt")).unwrap();
        std::os::unix::fs::symlink(&mine, d.join("ws/a.txt")).unwrap();
        std::fs::remove_dir_all(d.join("ws/sub")).unwrap();
        std::os::unix::fs::symlink(d.join("outside"), d.join("ws/sub")).unwrap();
        let u = c.undo().unwrap();
        assert_eq!(std::fs::read_to_string(&mine).unwrap() + &std::fs::read_to_string(&also_mine).unwrap(), "minemine");
        assert_eq!((u.failed.len(), u.restored), (3, vec![d.join("ws/fine.txt")]));
        assert_eq!(std::fs::read_to_string(d.join("ws/fine.txt")).unwrap(), "before");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn controls_share_mode() {
        let c = Controls::new(Mode::Plan);
        let d = c.clone();
        d.set_mode(Mode::Auto);
        assert_eq!(c.mode(), Mode::Auto);
        assert!(c.unattended());
        // With others in the room, someone has to say yes.
        *lock(&c.audience) = "room".into();
        assert!(d.mode() == Mode::Auto && !d.unattended());
        *lock(&c.audience) = crate::native_memory::OWNER.into();
        d.user_answers.store(true, Ordering::Relaxed);
        assert!(!c.unattended());
        d.set_mode(Mode::Ask);
        d.user_answers.store(false, Ordering::Relaxed);
        assert!(!c.unattended());
    }
}
