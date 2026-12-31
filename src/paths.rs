//! Where things live.
//!
//! Home (`~/.ezharness`, override with `EZHARNESS_HOME`) holds what follows
//! the agent everywhere: `SOUL.md`, `USER.md`, `MEMORY.md`, global
//! `skills/`, prompt history and shared tool caches.
//!
//! Each workspace has a folder of its own there, `projects/<name>` (see
//! `project_folder`), with what belongs to that workspace only: its notes
//! (`MEMORY.md`, `SOUL.md`, `instructions.md`), `skills/`, `sessions/`, the
//! agent's `scratch/` pad, and the gateway's jobs, reminders and cards. The
//! workspace keeps only the user's files. The jail and the sandbox let the agent
//! use the scratchpad and skills there, and the owner's notes (see `place`).
use crate::os::Real;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Paths {
    pub home: PathBuf,
    pub root: PathBuf,
    /// The workspace's folder in the home.
    pub state: PathBuf,
    /// Skill folders of the enabled plugins.
    pub plugin_skills: Vec<PathBuf>,
}

/// The folder in ezharness's home that can be a workspace.
pub const WORKSPACE: &str = "workspace";

/// The folder in the home with a folder for each workspace.
pub const PROJECTS: &str = "projects";

/// Identify the running binary's release rather than the installer's current link.
pub fn installed_release_id() -> Option<String> {
    let executable = std::env::current_exe().ok()?.real().ok()?;
    let release = executable.parent()?;
    let releases = release.parent()?;
    if releases.file_name()? != "releases" || releases.parent()?.file_name()? != ".ezharness-install" {
        return None;
    }
    let id = release.file_name()?.to_str()?;
    (id.len() <= 128 && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+')))
        .then(|| id.to_owned())
}

/// The file in a workspace's folder that says which workspace it's for.
const PATH_FILE: &str = "path";

/// Longer names get a hash instead of the rest: a file name has at most 255 bytes.
const MAX_NAME: usize = 200;

/// The owner's notes on a workspace, in its folder.
pub const NOTES: [&str; 3] = ["MEMORY.md", "SOUL.md", "instructions.md"];

/// What the agent may use of a workspace's folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The scratchpad and skills: for everyone it works for.
    Shared,
    /// The notes: for the owner.
    Notes,
    /// ezharness's own, like saved conversations and jobs: never.
    Own,
}

/// `rest` is a path in a workspace's folder.
pub fn place(rest: &Path) -> Place {
    let mut parts = rest.components().map(|c| c.as_os_str());
    match (parts.next(), parts.next()) {
        (Some(d), _) if d == "scratch" || d == "skills" => Place::Shared,
        (Some(f), None) if NOTES.iter().any(|n| f == *n) => Place::Notes,
        _ => Place::Own,
    }
}

/// Where a workspace's things were, before they had a folder in the home.
const OLD: &str = ".ezharness";
/// What ezharness put in that folder, to keep it out of Git.
const OLD_GITIGNORE: &str = "# ezharness workspace state.\n# Project memory (MEMORY.md), skills/ and SOUL.md are meant to be shareable;\n# the rest is per-machine.\nscratch/\nsessions/\nbackups/\ncache/\n";
/// Only a home has these. A `.ezharness` folder with one of them isn't a workspace's.
const IN_A_HOME: [&str; 7] = [PROJECTS, "memory.sqlite3", ".env", "config.toml", "plugins.json", "history.jsonl", "connectors"];

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `projects/<name>` in the home. The name is the workspace's path with all but
/// letters and digits made `-`, as Claude Code does. A long path, or one whose
/// name another workspace has (`/a/b-c` and `/a-b/c`), gets a part of its hash.
fn project_folder(home: &Path, root: &Path) -> PathBuf {
    let projects = crate::os::real_so_far(home).join(PROJECTS);
    let name: String = root.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let hashed = || format!("{}-{}", &name[..name.len().min(MAX_NAME)], &hex(&Sha256::digest(root.as_os_str().as_encoded_bytes()))[..8]);
    if name.len() > MAX_NAME {
        return projects.join(hashed());
    }
    match std::fs::read(projects.join(&name).join(PATH_FILE)) {
        Ok(theirs) if theirs != root.as_os_str().as_encoded_bytes() => projects.join(hashed()),
        _ => projects.join(name),
    }
}

pub const TOLD: &str = "told";

/// The folders of all workspaces, and which workspace each is for.
pub fn projects(home: &Path) -> Vec<(PathBuf, PathBuf)> {
    let folders = std::fs::read_dir(home.join(PROJECTS)).into_iter().flatten().flatten().map(|f| f.path());
    folders.filter_map(|f| Some((f.clone(), String::from_utf8_lossy(&std::fs::read(f.join(PATH_FILE)).ok()?).into_owned().into()))).collect()
}

impl Paths {
    pub fn new(home: PathBuf, root: PathBuf) -> Self {
        let state = project_folder(&home, &root);
        Self { home, root, state, plugin_skills: vec![] }
    }
    pub fn scratch(&self) -> PathBuf {
        self.state.join("scratch")
    }
    pub fn sessions(&self) -> PathBuf {
        self.state.join("sessions")
    }
    /// What other programs hand the gateway (`tell.rs`).
    pub fn told(&self) -> PathBuf {
        self.state.join(TOLD)
    }
    pub fn project_memory(&self) -> PathBuf {
        self.state.join("MEMORY.md")
    }
    pub fn instructions(&self) -> PathBuf {
        self.state.join("instructions.md")
    }
    pub fn global_memory(&self) -> PathBuf {
        self.home.join("MEMORY.md")
    }
    pub fn user_profile(&self) -> PathBuf {
        self.home.join("USER.md")
    }
    pub fn soul_home(&self) -> PathBuf {
        self.home.join("SOUL.md")
    }
    pub fn soul_project(&self) -> PathBuf {
        self.state.join("SOUL.md")
    }
    pub fn skills_project(&self) -> PathBuf {
        self.state.join("skills")
    }
    pub fn skills_global(&self) -> PathBuf {
        self.home.join("skills")
    }
    pub fn history(&self) -> PathBuf {
        self.home.join("history.jsonl")
    }
    /// Shared caches for sandboxed commands (`XDG_CACHE_HOME`), so tools keep
    /// their caches without seeing the user's real `~/.cache`.
    pub fn tool_cache(&self) -> PathBuf {
        self.home.join("cache")
    }

    /// Is it one of ezharness's own files? Those of a workspace in its home
    /// aren't, nor what the agent may use of the workspace's folder.
    pub fn is_own(&self, p: &Path) -> bool {
        let agents = p.strip_prefix(&self.state).is_ok_and(|rest| place(rest) != Place::Own);
        !agents && self.home.real().is_ok_and(|h| p.starts_with(&h) && !(self.root.starts_with(&h) && p.starts_with(&self.root)))
    }

    /// Create folders and seed default files, and bring what a workspace had in
    /// `.ezharness` to its folder. Never overwrites anything. Says what it had to
    /// leave, because it was in both places.
    pub fn ensure(&self) -> std::io::Result<Vec<PathBuf>> {
        // Prompts, notes and logins are in there: for the user only.
        crate::os::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700).create(&self.home)?;
        for d in [&self.skills_global(), &self.tool_cache()] {
            std::fs::create_dir_all(d)?;
        }
        // Saved conversations are in there: for the user only.
        crate::os::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700).create(&self.state)?;
        self.claim()?;
        let kept = self.move_old();
        for d in [&self.scratch(), &self.sessions(), &self.skills_project()] {
            std::fs::create_dir_all(d)?;
        }
        seed(&self.soul_home(), crate::soul::DEFAULT_SOUL)?;
        seed(&self.home.join(crate::sandbox::BUNFIG), crate::sandbox::DEFAULT_BUNFIG)?;
        Ok(kept)
    }

    /// Say whose the folder is, or find that it's another workspace's. The file
    /// appears whole, so another start at the same time reads all of it.
    fn claim(&self) -> std::io::Result<()> {
        let (file, me) = (self.state.join(PATH_FILE), self.root.as_os_str().as_encoded_bytes());
        if !file.exists() {
            let draft = self.state.join(format!(".{PATH_FILE}-{}", std::process::id()));
            let _ = std::fs::remove_file(&draft);
            std::fs::OpenOptions::new().write(true).create_new(true).open(&draft)?.write_all(me)?;
            let linked = std::fs::hard_link(&draft, &file);
            let _ = std::fs::remove_file(&draft);
            match linked {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
                _ => {}
            }
        }
        if std::fs::read(&file)? != me {
            return Err(std::io::Error::other(format!("{} is another workspace's. Start again to get one of its own", self.state.display())));
        }
        Ok(())
    }

    /// Before, a workspace's things were in its `.ezharness` folder, and its jobs,
    /// reminders and cards in the home, with its path's hash in their names.
    fn move_old(&self) -> Vec<PathBuf> {
        let mut kept = vec![];
        let old = self.root.join(OLD);
        let theirs = |d: &Path| d.real().ok() == self.home.real().ok() || IN_A_HOME.iter().any(|f| std::fs::symlink_metadata(d.join(f)).is_ok());
        if std::fs::symlink_metadata(&old).is_ok_and(|m| m.is_dir()) && !theirs(&old) {
            let ignore = old.join(".gitignore");
            if std::fs::read_to_string(&ignore).is_ok_and(|t| t == OLD_GITIGNORE) {
                let _ = std::fs::remove_file(&ignore);
            }
            merge(&old, &self.state, &mut kept);
        }
        let hash = hex(&Sha256::digest(self.root.as_os_str().as_encoded_bytes()));
        for (from, to) in [("jobs", "jobs.json"), ("reminders", "reminders.json")] {
            let file = self.home.join(format!("{from}-{hash}.json"));
            if std::fs::symlink_metadata(&file).is_ok() {
                put(&file, &self.state.join(to), &mut kept);
            }
            if std::fs::symlink_metadata(&file).is_err() {
                let _ = std::fs::remove_file(self.home.join(format!("{from}-{hash}.lock")));
            }
        }
        let cards = self.home.join(format!("gateway-cards-{hash}"));
        if std::fs::symlink_metadata(&cards).is_ok() {
            put(&cards, &self.state.join("cards"), &mut kept);
        }
        kept
    }

    /// `src/main.rs` for paths in the workspace, `~/…` for paths in home.
    pub fn show(&self, p: &Path) -> String {
        if let Ok(r) = p.strip_prefix(&self.root) {
            let s = r.to_string_lossy().replace('\\', "/");
            return if s.is_empty() { ".".into() } else { s };
        }
        tilde(p)
    }
}

/// Move what's in `from` to `to`, and what's in both of their folders too.
fn merge(from: &Path, to: &Path, kept: &mut Vec<PathBuf>) {
    match std::fs::read_dir(from) {
        Ok(entries) => {
            for e in entries.flatten() {
                put(&e.path(), &to.join(e.file_name()), kept);
            }
        }
        Err(_) => kept.push(from.to_path_buf()),
    }
    let _ = std::fs::remove_dir(from);
}

/// Move `from` to `to`, unless it's there already: then what's there stays.
fn put(from: &Path, to: &Path, kept: &mut Vec<PathBuf>) {
    let dir = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    match std::fs::symlink_metadata(to) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if moved(from, to).is_err() {
                kept.push(from.to_path_buf());
            }
        }
        Ok(_) if dir(from) && dir(to) => merge(from, to, kept),
        _ => kept.push(from.to_path_buf()),
    }
}

/// Rename it, or copy it from another filesystem and delete it there.
fn moved(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::rename(from, to) {
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            let mut name = std::ffi::OsString::from(".moving-");
            name.push(to.file_name().unwrap_or_default());
            let draft = to.with_file_name(name);
            let _ = remove(&draft);
            if let Err(e) = copy(from, &draft).and_then(|_| std::fs::rename(&draft, to)) {
                let _ = remove(&draft);
                return Err(e);
            }
            remove(from)
        }
        r => r,
    }
}

fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    let m = std::fs::symlink_metadata(from)?;
    if m.is_symlink() {
        #[cfg(unix)]
        return std::os::unix::fs::symlink(std::fs::read_link(from)?, to);
        #[cfg(windows)]
        return if std::fs::metadata(from).is_ok_and(|t| t.is_dir()) {
            std::os::windows::fs::symlink_dir(std::fs::read_link(from)?, to)
        } else {
            std::os::windows::fs::symlink_file(std::fs::read_link(from)?, to)
        };
    } else if m.is_dir() {
        std::fs::create_dir(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            copy(&e.path(), &to.join(e.file_name()))?;
        }
        std::fs::set_permissions(to, m.permissions())
    } else if m.is_file() {
        std::fs::copy(from, to).map(|_| ())
    } else {
        // A socket or a pipe: nothing in it to keep.
        Ok(())
    }
}

fn remove(p: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(p)?.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) }
}

pub fn tilde(p: &Path) -> String {
    let home = crate::config::home_dir();
    match p.strip_prefix(&home).or_else(|_| p.strip_prefix(crate::os::real_so_far(&home))) {
        Ok(r) if !home.as_os_str().is_empty() && home != Path::new("/") => {
            let s = r.to_string_lossy();
            if s.is_empty() { "~".into() } else { format!("~{}{s}", std::path::MAIN_SEPARATOR) }
        }
        _ => p.to_string_lossy().into_owned(),
    }
}

fn seed(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Nor does this follow a link (see `write_atomic`).
    match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut f) => f.write_all(text.as_bytes()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// Write a file atomically (temp file + rename) so a crash never leaves half a file.
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // One for each write: a chat and a job can save the same file at once.
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let tmp = path.with_extension(format!("tmp-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    // The agent's commands can write in some of these folders too. Never write
    // through a link that one left there: it can lead out of the workspace.
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    let done = f.write_all(data).and_then(|_| {
        drop(f);
        std::fs::rename(&tmp, path)
    });
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Dir {
        fn new(tag: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("ezh-paths-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Dir(d.real().unwrap())
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn writing_does_not_follow_planted_links() {
        let d = std::env::temp_dir().join(format!("ezh-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (victim, file) = (d.join("victim"), d.join("a.jsonl"));
        std::fs::write(&victim, "mine").unwrap();
        // What a command in the workspace could leave there.
        for n in 0..2_000 {
            std::os::unix::fs::symlink(&victim, d.join(format!("a.tmp-{}-{n}", std::process::id()))).unwrap();
        }
        write_atomic(&file, b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "mine");
        assert!(std::fs::symlink_metadata(&file).unwrap().is_file());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        write_atomic(&file, b"newer").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "newer");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn two_that_write_the_same_file_never_mix() {
        let d = Dir::new("both");
        let file = d.0.join("MEMORY.md");
        let texts: Vec<Vec<u8>> = (0..4u8).map(|i| vec![b'a' + i; 200_000 + usize::from(i)]).collect();
        std::thread::scope(|s| {
            for t in &texts {
                s.spawn(|| (0..40).for_each(|_| write_atomic(&file, t).unwrap()));
            }
            for _ in 0..200 {
                if let Ok(got) = std::fs::read(&file) {
                    assert!(texts.contains(&got), "{} bytes, not one whole text", got.len());
                }
            }
        });
        assert_eq!(std::fs::read_dir(&d.0).unwrap().count(), 1, "no drafts are left");
    }

    #[test]
    fn show_is_relative_inside_root() {
        let p = Paths::new(PathBuf::from("/h/.ezharness"), PathBuf::from("/w/proj"));
        assert_eq!(p.show(Path::new("/w/proj/src/a.rs")), "src/a.rs");
        assert_eq!(p.show(Path::new("/w/proj")), ".");
        assert_eq!(p.show(Path::new("/elsewhere/x")), "/elsewhere/x");
    }

    #[test]
    fn each_workspace_has_a_folder_named_after_its_path() {
        let d = Dir::new("names");
        let home = d.0.join("home");
        let p = Paths::new(home.clone(), PathBuf::from("/home/you/.ezharness/workspace"));
        assert_eq!(p.state, home.join("projects/-home-you--ezharness-workspace"));
        assert_eq!(p.scratch(), p.state.join("scratch"));
        // Not ASCII, or very long: still one name each.
        let odd = Paths::new(home.clone(), PathBuf::from("/srv/café"));
        assert_eq!(odd.state.file_name().unwrap(), "-srv-caf-");
        let long = Paths::new(home.clone(), PathBuf::from(format!("/{}", "a".repeat(300))));
        let name = long.state.file_name().unwrap().len();
        assert!(name < 255 && name == MAX_NAME + 9, "{name}");
        // Two paths with the same name: the second gets a hash, and keeps it.
        let (a, b) = (d.0.join("a/b-c"), d.0.join("a-b/c"));
        let first = Paths::new(home.clone(), a.clone());
        first.ensure().unwrap();
        let second = Paths::new(home.clone(), b.clone());
        assert_ne!(first.state, second.state);
        assert!(second.state.to_string_lossy().starts_with(&*first.state.to_string_lossy()));
        second.ensure().unwrap();
        assert_eq!(Paths::new(home.clone(), a).state, first.state);
        assert_eq!(Paths::new(home.clone(), b.clone()).state, second.state);
        // A folder that's another workspace's isn't used.
        let taken = Paths { state: first.state.clone(), ..Paths::new(home, b) };
        assert!(taken.ensure().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn what_was_in_the_workspace_moves_to_its_folder_once() {
        let d = Dir::new("move");
        let (home, root) = (d.0.join("home"), d.0.join("ws"));
        let old = root.join(".ezharness");
        for (file, text) in [("MEMORY.md", "notes"), ("instructions.md", "rules"), ("sessions/chats.json", "{}"), ("scratch/results/s/1.txt", "out"), ("skills/x/SKILL.md", "skill"), (".gitignore", OLD_GITIGNORE)] {
            std::fs::create_dir_all(old.join(file).parent().unwrap()).unwrap();
            std::fs::write(old.join(file), text).unwrap();
        }
        std::os::unix::fs::symlink("results/s/1.txt", old.join("scratch/link")).unwrap();
        let hash = hex(&Sha256::digest(root.as_os_str().as_encoded_bytes()));
        std::fs::create_dir_all(home.join(format!("gateway-cards-{hash}"))).unwrap();
        for (file, text) in [(format!("jobs-{hash}.json"), "jobs"), (format!("jobs-{hash}.lock"), ""), (format!("reminders-{hash}.json"), "later"), (format!("gateway-cards-{hash}/c.json"), "card"), ("jobs-other.json".into(), "theirs")] {
            std::fs::write(home.join(file), text).unwrap();
        }
        let p = Paths::new(home.clone(), root.clone());
        assert_eq!(p.ensure().unwrap(), Vec::<PathBuf>::new());
        assert!(!old.exists(), "the workspace has only the user's files");
        let s = &p.state;
        for (file, text) in [("MEMORY.md", "notes"), ("instructions.md", "rules"), ("sessions/chats.json", "{}"), ("scratch/results/s/1.txt", "out"), ("scratch/link", "out"), ("skills/x/SKILL.md", "skill"), ("jobs.json", "jobs"), ("reminders.json", "later"), ("cards/c.json", "card"), ("path", root.to_str().unwrap())] {
            assert_eq!(std::fs::read_to_string(s.join(file)).unwrap(), text, "{file}");
        }
        assert!(std::fs::symlink_metadata(s.join("scratch/link")).unwrap().is_symlink());
        assert!(!s.join(".gitignore").exists() && !home.join(format!("jobs-{hash}.lock")).exists());
        assert!(home.join("jobs-other.json").exists(), "another workspace's stay");
        // An older ezharness made the folder again: what's new comes over, what's in both stays.
        std::fs::create_dir_all(old.join("scratch")).unwrap();
        std::fs::write(old.join("MEMORY.md"), "older").unwrap();
        std::fs::write(old.join("scratch/new.txt"), "new").unwrap();
        assert_eq!(p.ensure().unwrap(), vec![old.join("MEMORY.md")]);
        assert_eq!(std::fs::read_to_string(s.join("MEMORY.md")).unwrap(), "notes");
        assert_eq!(std::fs::read_to_string(s.join("scratch/new.txt")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(old.join("MEMORY.md")).unwrap(), "older");
    }

    #[test]
    fn a_home_is_never_moved() {
        let d = Dir::new("home");
        // The workspace is the user's home, with ezharness's home in it.
        let home = d.0.join(".ezharness");
        std::fs::create_dir_all(home.join("sessions")).unwrap();
        std::fs::write(home.join("MEMORY.md"), "global").unwrap();
        let p = Paths::new(home.clone(), d.0.clone());
        p.ensure().unwrap();
        assert!(home.join("sessions").is_dir() && home.join("MEMORY.md").is_file());
        // Another home, from before EZHARNESS_HOME was set.
        let other = Paths::new(d.0.join("elsewhere"), d.0.clone());
        std::fs::write(home.join("memory.sqlite3"), "").unwrap();
        other.ensure().unwrap();
        assert!(home.join("sessions").is_dir() && home.join("memory.sqlite3").is_file());
    }

    #[test]
    fn the_agent_may_use_the_scratchpad_skills_and_notes_only() {
        for (rest, want) in [
            ("scratch", Place::Shared),
            ("scratch/results/s/1.txt", Place::Shared),
            ("skills/x/SKILL.md", Place::Shared),
            ("MEMORY.md", Place::Notes),
            ("SOUL.md", Place::Notes),
            ("instructions.md", Place::Notes),
            ("", Place::Own),
            ("sessions", Place::Own),
            ("sessions/chats.json", Place::Own),
            ("jobs.json", Place::Own),
            ("cards/c.json", Place::Own),
            ("path", Place::Own),
            ("MEMORY.md/x", Place::Own),
        ] {
            assert_eq!(place(Path::new(rest)), want, "{rest}");
        }
        let p = Paths::new(PathBuf::from("/nonexistent/h"), PathBuf::from("/w"));
        assert!(!p.is_own(&p.scratch().join("a")) && !p.is_own(&p.project_memory()));
    }
}
