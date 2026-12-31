//! The folder jail.
//!
//! Two layers keep the agent inside its workspace:
//!
//! * [`Jail`] confines the harness's own file tools: every path is resolved
//!   (symlinks included) and must land inside the workspace; `.git` internals
//!   are never written (a planted hook would run outside any sandbox).
//! * [`Sandbox`] confines shell commands at the OS level, so even a clever
//!   command cannot reach outside:
//!   - **bwrap** (bubblewrap, preferred): the whole filesystem is read-only,
//!     `/home`, `/mnt`, `/media` and `/run` are hidden behind empty
//!     tmpfs mounts, then only the workspace (writable), `.git` (read-only)
//!     and toolchains are mapped back in. Session buses, SSH agents and
//!     docker sockets are unreachable.
//!   - **Landlock** (fallback, any modern kernel, no namespaces needed): reads
//!     are limited to system folders, toolchains and the workspace; writes to
//!     the workspace, temp folders and tool caches.
//!   - **off**: nothing. In auto mode, commands then ask before running.
use crate::os::Real;
use crate::config::SandboxPref;
use crate::plugins::Access;
use crate::wall::Wall;
use std::collections::BTreeSet;
#[cfg(unix)]
use std::ffi::CString;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

// ───────────────────────────── Jail ─────────────────────────────

/// Folders outside the workspace that the user lets the agent read and change.
#[derive(Clone, Debug, Default)]
pub struct Folders(pub Vec<PathBuf>);

impl Folders {
    /// Where they really are, and a notice for each that can't be used.
    pub fn new(picked: &[PathBuf], notices: &mut Vec<String>) -> Folders {
        let homes: Vec<PathBuf> = [crate::config::home_dir(), crate::config::home()].iter().filter_map(|h| h.real().ok()).collect();
        let mut found = vec![];
        for p in picked {
            match p.real() {
                Err(e) => notices.push(format!("the folder {} can't be used: {e}", p.display())),
                Ok(r) if homes.iter().any(|h| h.starts_with(&r)) || homes.get(1).is_some_and(|h| r.starts_with(h)) => {
                    notices.push(format!("the folder {} isn't used: it has ezharness's own settings and logins in it. Pick a folder inside it", p.display()));
                }
                Ok(r) => found.push(r),
            }
        }
        Folders(found)
    }

    fn has(&self, p: &Path) -> bool {
        self.0.iter().any(|f| p.starts_with(f))
    }
}

/// Folders with logins, or with another project's chats.
pub(crate) fn is_private_dir(name: &std::ffi::OsStr) -> bool {
    [".ezharness", ".ssh", ".gnupg", ".aws", ".kube", ".docker"].iter().any(|d| name == *d)
}

#[derive(Clone, Debug)]
pub struct Jail {
    root: PathBuf,
    folders: Folders,
    /// The workspace's folder in ezharness's home (see `paths::place`).
    project: Option<PathBuf>,
}

impl Jail {
    /// `root` must already be canonical.
    pub fn new(root: PathBuf) -> Self {
        Self { root, folders: Folders::default(), project: None }
    }

    pub fn with(mut self, folders: Folders) -> Self {
        self.folders = folders;
        self
    }

    /// With the workspace's folder in ezharness's home, for its scratchpad,
    /// skills and notes.
    pub fn project(mut self, dir: &Path) -> Self {
        self.project = Some(dir.to_path_buf());
        self
    }

    pub fn folders(&self) -> &Folders {
        &self.folders
    }

    /// Where it is in the workspace's folder in ezharness's home, if it's there.
    fn in_project<'a>(&self, p: &'a Path) -> Option<&'a Path> {
        p.strip_prefix(self.project.as_ref()?).ok()
    }

    /// Is it in a folder that the user picked, and not in the workspace?
    pub fn is_outside(&self, p: &Path) -> bool {
        !p.starts_with(&self.root) && self.in_project(p).is_none()
    }

    /// Never shown, in a folder that the user picked.
    pub fn is_private(&self, p: &Path) -> bool {
        self.is_outside(p) && p.components().any(|c| is_private_dir(c.as_os_str()))
    }

    /// Not for the agent, when it works for someone (`owner`: for the owner, in
    /// conversation `session`). In the workspace's folder: ezharness's own
    /// files, and from others the notes and other conversations' results. Else:
    /// what's private in the folders that the user picked, and from others those
    /// folders and what's in an older `.ezharness` folder (see `is_owner_path`).
    pub fn hides(&self, p: &Path, owner: bool, session: &str) -> bool {
        if let Some(rest) = self.in_project(p) {
            return match crate::paths::place(rest) {
                crate::paths::Place::Own => true,
                crate::paths::Place::Notes => !owner,
                crate::paths::Place::Shared => !owner && is_owner_path(&Path::new(".ezharness").join(rest), session),
            };
        }
        // The workspace can be in a `.ezharness` folder itself.
        self.is_private(p) || !owner && (self.is_outside(p) || is_owner_path(p.strip_prefix(&self.root).unwrap_or(p), session))
    }

    /// May the file tools use it at all?
    fn allows(&self, p: &Path) -> Result<(), String> {
        let place = self.in_project(p).map(crate::paths::place);
        if place == Some(crate::paths::Place::Own) {
            return Err("that's one of ezharness's own files".into());
        }
        if place.is_none() && self.is_outside(p) && !self.folders.has(p) {
            return Err(format!("outside the workspace — the harness is jailed to {}{}", self.root.display(), if !self.folders.0.is_empty() { " and the folders the user picked" } else { "" }));
        }
        if is_session_path(p) {
            return Err(SESSIONS_ARE_PRIVATE.into());
        }
        Ok(())
    }

    /// Resolve a user/model supplied path to an absolute path inside the
    /// workspace, following symlinks. Fails for anything that escapes.
    pub fn resolve(&self, input: &str) -> Result<PathBuf, String> {
        let full = self.locate(input)?;
        self.allows(&full).map_err(|e| format!("{}: {e}", input.trim()))?;
        Ok(full)
    }

    /// Where a path from the agent is, wherever that is: for full access.
    pub fn locate(&self, input: &str) -> Result<PathBuf, String> {
        let input = input.trim();
        if input.is_empty() {
            return Err("empty path".into());
        }
        let expanded = match input.strip_prefix("~/") {
            Some(rest) => crate::config::home_dir().join(rest),
            None => PathBuf::from(input),
        };
        let p = expanded.as_path();
        let joined = if p.is_absolute() { p.to_path_buf() } else { self.root.join(p) };
        let mut norm = PathBuf::new();
        for c in joined.components() {
            match c {
                Component::Prefix(_) | Component::RootDir => norm.push(c.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => {
                    norm.pop();
                }
                Component::Normal(s) => norm.push(s),
            }
        }
        // Canonicalize the longest existing prefix; the rest does not exist
        // yet, so it cannot contain symlinks — unless it is a dangling one.
        let mut existing = norm.clone();
        let mut tail: Vec<std::ffi::OsString> = Vec::new();
        let resolved = loop {
            match existing.real() {
                Ok(c) => break c,
                Err(_) => {
                    if std::fs::symlink_metadata(&existing).is_ok_and(|m| m.file_type().is_symlink()) {
                        return Err(format!("{input}: is (or passes through) a dangling symlink"));
                    }
                    match existing.file_name() {
                        Some(n) => tail.push(n.to_os_string()),
                        None => return Err(format!("{input}: cannot be resolved")),
                    }
                    if !existing.pop() {
                        return Err(format!("{input}: cannot be resolved"));
                    }
                }
            }
        };
        let mut full = resolved;
        for n in tail.iter().rev() {
            full.push(n);
        }
        Ok(full)
    }

    /// Open a resolved path for reading, and say where the file really is. A
    /// command could have put a link there after `resolve` looked, so this goes
    /// by the file that did open.
    pub fn open(&self, p: &Path) -> Result<(std::fs::File, PathBuf), String> {
        let (f, real) = self.open_any(p)?;
        self.allows(&real).map_err(|e| format!("{}: {e}", self.rel(p)))?;
        Ok((f, real))
    }

    /// The same, wherever the file is: for full access.
    pub fn open_any(&self, p: &Path) -> Result<(std::fs::File, PathBuf), String> {
        use crate::os::OpenOptionsExt;
        // Not waiting: a named pipe would, for someone to write to it.
        let f = std::fs::OpenOptions::new().read(true).custom_flags(crate::os::O_NOFOLLOW | crate::os::O_NONBLOCK).open(p).map_err(|e| format!("{}: {e}", self.rel(p)))?;
        let real = crate::os::real_path(&f, p).or_else(|_| p.real()).map_err(|e| format!("{}: {e}", self.rel(p)))?;
        Ok((f, real))
    }

    /// Writes are refused inside `.git` (hooks/config would run unsandboxed).
    pub fn check_writable(&self, p: &Path) -> Result<(), String> {
        let rel = p.strip_prefix(&self.root).unwrap_or(p);
        // In any case: on Windows, `.GIT` is the same folder.
        if rel.components().any(|c| c.as_os_str().eq_ignore_ascii_case(".git")) {
            return Err(format!("{}: .git internals are read-only for the agent (use git commands instead)", self.rel(p)));
        }
        Ok(())
    }

    pub fn rel(&self, p: &Path) -> String {
        match p.strip_prefix(&self.root) {
            Ok(r) => {
                let s = r.to_string_lossy().replace('\\', "/");
                if s.is_empty() { ".".into() } else { s }
            }
            Err(_) => p.to_string_lossy().into_owned(),
        }
    }
}

const SESSIONS_ARE_PRIVATE: &str = "saved conversations are private. Use session_search for what you may see of them";

/// A saved conversation: in a workspace's folder in ezharness's home, or in an
/// older `.ezharness` folder of a project. It can be from another chat, with
/// other people.
pub fn is_session_path(p: &Path) -> bool {
    let parts: Vec<_> = p.components().map(|c| c.as_os_str()).collect();
    parts.windows(2).any(|w| w[0] == ".ezharness" && w[1] == "sessions")
        || parts.windows(4).any(|w| w[0] == ".ezharness" && w[1] == crate::paths::PROJECTS && w[3] == "sessions")
}

/// ezharness's own files in a workspace, like notes: only the owner sees them.
/// The scratchpad and skills are for everyone, except for the results that
/// another conversation than `session` left in the scratchpad.
pub fn is_owner_path(p: &Path, session: &str) -> bool {
    let parts: Vec<_> = p.components().map(|c| c.as_os_str()).collect();
    let is = |i: usize, name: &str| parts.get(i).is_some_and(|x| *x == name);
    (0..parts.len()).any(|i| {
        is(i, ".ezharness")
            && parts.len() > i + 1
            && !is(i + 1, "skills")
            && (!is(i + 1, "scratch") || is(i + 2, "results") && parts.len() > i + 3 && !is(i + 3, session))
    })
}

pub fn is_secret_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == ".env"
        || n.starts_with("memory.sqlite3")
        || n == "memory-matrix-owner.json"
        || (n.starts_with(".env.") && !n.ends_with(".example") && !n.ends_with(".sample") && !n.ends_with(".template"))
        || n.ends_with(".pem")
        || n.ends_with(".key")
        || n.ends_with(".p12")
        || n.ends_with(".pfx")
        || n.starts_with("id_rsa")
        || n.starts_with("id_ed25519")
        || n.starts_with("id_ecdsa")
        || n == ".netrc"
        || n == ".git-credentials"
        || n == ".npmrc"
        || n == ".pypirc"
        || n == "credentials.json"
}

/// A secret by its name, or anything kept in a `secrets` folder: commands may
/// use those, but file tools don't show them.
pub fn is_secret_path(p: &Path) -> bool {
    p.file_name().map(|n| is_secret_name(&n.to_string_lossy())).unwrap_or(false)
        || p.parent().is_some_and(|d| d.components().any(|c| c.as_os_str().eq_ignore_ascii_case("secrets")))
}

// ──────────────────────────── Sandbox ───────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Bwrap,
    Landlock,
    Off,
}

impl Backend {
    pub fn label(self) -> &'static str {
        match self {
            Backend::Bwrap => "bwrap",
            Backend::Landlock => "landlock",
            Backend::Off => "off",
        }
    }
}

struct Landlock {
    #[cfg(unix)]
    fd: OwnedFd,
    abi: i32,
}

pub struct Sandbox {
    pub backend: Backend,
    /// Why the sandbox is what it is (shown in /sandbox and the welcome screen).
    pub note: String,
    root: PathBuf,
    ro: Vec<PathBuf>,
    rw: Vec<PathBuf>,
    protect: Vec<PathBuf>,
    hide: Vec<PathBuf>,
    mask: Vec<PathBuf>,
    net: bool,
    folders: Folders,
    /// The workspace's folder in ezharness's home (see `paths::place`).
    project: Option<PathBuf>,
    landlock: Option<Landlock>,
    pub cache_dir: PathBuf,
    /// The commands' own package caches, and where the user's would be.
    caches: Vec<(PathBuf, PathBuf)>,
    /// Programs the service may not have in its PATH.
    bins: Vec<PathBuf>,
}

/// A program of a plugin, and what it gets to see.
pub struct Confined<'a> {
    /// The plugin's folder, shown as `/plugin`.
    pub plugin: Option<&'a Path>,
    pub argv: &'a [String],
    pub access: Access,
    /// A folder of its own that it can write in, shown as `/data`.
    pub data: Option<&'a Path>,
    /// Other things to show it, read-only, and where.
    pub show: &'a [(PathBuf, PathBuf)],
    /// It works for the owner, so it may see their notes (see `is_owner_path`).
    // Windows has nothing to hide them with.
    #[cfg_attr(windows, allow(dead_code))]
    pub owner: bool,
}

/// Folders with programs under `$HOME`, which services don't have in their PATH.
const HOME_BIN: [&str; 2] = [".local/bin", ".bun/bin"];

/// Where a program is, links followed. Those folders too.
pub fn program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).chain(HOME_BIN.map(|d| crate::config::home_dir().join(d))).filter(|d| d.is_absolute()).find_map(|d| d.join(name).real().ok().filter(|p| p.is_file()))
}

/// Toolchains under `$HOME` that commands may read (and execute).
const HOME_RO: &[&str] = &[
    ".cargo/bin", ".cargo/env", ".cargo/config.toml", ".cargo/config", ".rustup", ".nvm", ".local/bin", ".local/lib",
    ".local/share/pnpm", ".local/share/uv", ".pyenv", ".bun/bin", ".deno/bin", "go/bin", ".sdkman", ".asdf", ".volta",
    ".gitconfig", ".config/git", ".dotnet", ".ghcup", ".opam", ".elan", ".nimble", ".rbenv", ".juliaup",
];
/// Package caches under `$HOME`. Commands get their own, in ezharness's cache
/// folder, where the tools look: the user's are only for the user. Code in them
/// runs when the user builds, outside of the sandbox, and a change there shows
/// nowhere. Not `.bun/install`: it also has the programs that the user installed.
const HOME_RW: &[&str] = &[
    ".cargo/registry", ".cargo/git", ".npm", "go/pkg", ".gradle/caches", ".gradle/wrapper", ".m2/repository", ".pnpm-store",
    ".yarn/berry", ".nuget/packages",
];
/// Under Landlock, which can't put a folder in another place: the tools are
/// told where their caches are (in the commands' own folder of `HOME_RW`).
const CACHE_VARS: &[(&str, &str)] = &[
    ("CARGO_HOME", ".cargo"), ("GOMODCACHE", "go/pkg/mod"), ("npm_config_cache", ".npm"), ("GRADLE_USER_HOME", ".gradle"),
    ("npm_config_store_dir", ".pnpm-store"), ("YARN_GLOBAL_FOLDER", ".yarn/berry"), ("NUGET_PACKAGES", ".nuget/packages"),
];
/// What programs need of `/run`: the settings for name resolution. Not the
/// resolver's sockets: those would look up any name, without network, and a
/// name can carry data to whoever runs its domain. The rest is hidden. Services
/// listen there, and some give full control of the machine to the groups the
/// user is in (Docker, LXD).
const RUN_SETTINGS: &[&str] = &["/run/systemd/resolve", "/run/resolvconf", "/run/NetworkManager"];
/// Where NixOS has programs.
const RUN_PROGRAMS: &[&str] = &["/run/current-system", "/run/opengl-driver"];
/// Other users' and services' logs.
const LOGS: &str = "/var/log";
/// Settings for Bun in the sandbox, in ezharness's own home folder.
pub const BUNFIG: &str = "bunfig.toml";
pub const DEFAULT_BUNFIG: &str = "# Bun in the sandbox skips versions newer than this, in seconds (7 days).\n[install]\nminimumReleaseAge = 604800\n";
/// System folders Landlock lets commands read and execute.
const SYSTEM_RO: &[&str] = &["/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/etc", "/opt", "/run", "/var", "/snap", "/nix", "/sys", "/home/linuxbrew"];

/// A temp folder for the commands of a workspace, that lasts until the system
/// cleans up. Anyone may make a folder in `/tmp`, so it's checked.
#[cfg(windows)]
fn own_tmp(_: &Path) -> Option<PathBuf> {
    None
}

#[cfg(unix)]
fn own_tmp(root: &Path) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    use crate::os::{DirBuilderExt, MetadataExt};
    let mut h = std::hash::DefaultHasher::new();
    root.hash(&mut h);
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    // Tests remove the folder that theirs is in.
    let parent = if cfg!(test) { root.parent()? } else { Path::new("/tmp") };
    let dir = parent.join(format!("ezharness-{uid}-{:016x}", h.finish()));
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    let m = std::fs::symlink_metadata(&dir).ok()?;
    (m.is_dir() && m.uid() == uid && m.mode() & 0o077 == 0).then_some(dir)
}

/// What commands see of `/run`: files, and NixOS's programs.
fn run_ro() -> Vec<PathBuf> {
    let files = RUN_SETTINGS.iter().flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten()).map(|e| e.path()).filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file()));
    files.chain(existing(RUN_PROGRAMS.iter().map(PathBuf::from))).collect()
}

/// Said wherever plugins come up on Windows: at the start, in `/sandbox`, and
/// when one is enabled.
/// What a program on Windows gets of the environment.
#[cfg(windows)]
const WINDOWS_ENV: &[&str] = &[
    "PATH", "PATHEXT", "SystemRoot", "SystemDrive", "windir", "ComSpec", "TEMP", "TMP", "USERPROFILE", "HOMEDRIVE", "HOMEPATH",
    "APPDATA", "LOCALAPPDATA", "ProgramData", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "CommonProgramFiles", "CommonProgramW6432",
    "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE", "OS", "USERNAME", "LANG", "LC_ALL", "TZ",
];

pub const NO_SANDBOX_FOR_PLUGINS: &str = "Windows has no sandbox: plugin tools, hooks and MCP servers run with all your rights, whatever access they ask for. They can read, change and delete your files and use the network";

/// How a plugin sees a folder that bubblewrap shows it at `inside`. Windows
/// has no bubblewrap; there it's the real folder, with `/` for bash's sake.
pub fn mount(real: &Path, inside: &str) -> String {
    if cfg!(unix) { inside.to_string() } else { real.to_string_lossy().replace('\\', "/") }
}

/// Where something that bubblewrap shows a plugin (`/plugin`, `/data`, a
/// program) is for it: there in bubblewrap, and on Windows where it really is.
pub fn seen(p: &Confined, inside: &str) -> String {
    if cfg!(unix) {
        return inside.to_string();
    }
    let mounts = p.plugin.map(|d| (d.to_path_buf(), PathBuf::from("/plugin"))).into_iter()
        .chain(p.data.map(|d| (d.to_path_buf(), PathBuf::from("/data"))))
        .chain(p.show.iter().cloned());
    for (real, shown) in mounts {
        let shown = shown.to_string_lossy().replace('\\', "/");
        match inside.strip_prefix(shown.as_str()) {
            Some("") => return real.to_string_lossy().into_owned(),
            // `Path::join` puts a `\` after it on Windows.
            Some(rest) if rest.starts_with(['/', '\\']) => return real.join(rest.trim_start_matches(['/', '\\'])).to_string_lossy().into_owned(),
            _ => {}
        }
    }
    inside.to_string()
}

/// What Landlock lets commands read of the system: not the logs.
fn system_ro() -> Vec<PathBuf> {
    let var = std::fs::read_dir("/var").into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p != Path::new(LOGS));
    existing(SYSTEM_RO.iter().filter(|d| **d != "/var").map(PathBuf::from)).into_iter().chain(var).collect()
}

fn existing(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = paths.into_iter().filter(|p| p.exists()).collect();
    v.dedup();
    v
}

/// What's in a folder that the user picked.
#[derive(Default)]
struct Found {
    /// `.git` folders.
    repos: Vec<PathBuf>,
    private: Vec<PathBuf>,
    secret: Vec<PathBuf>,
}

/// Commits work in a repo, unless it's `locked`. What git runs (its config and
/// hooks) stays as it is: outside the sandbox, git would run that.
fn guard_git(c: &mut Command, git: &Path, locked: bool) {
    let kind = |p: &Path| std::fs::symlink_metadata(p).map(|m| m.file_type());
    let (config, hooks) = (git.join("config"), git.join("hooks"));
    let usual = kind(&config).is_ok_and(|t| t.is_file()) && kind(&hooks).is_ok_and(|t| t.is_dir());
    let odd = std::fs::read_to_string(&config).map(|s| s.to_ascii_lowercase()).is_ok_and(|s| s.contains("worktreeconfig") || s.contains("objectformat"));
    if locked || !usual || odd || kind(&git.join("commondir")).is_ok() {
        c.arg("--ro-bind").arg(git).arg(git);
        return;
    }
    c.arg("--bind").arg(git).arg(git);
    let worktrees = std::fs::read_dir(git.join("worktrees")).into_iter().flatten().flatten().flat_map(|e| ["commondir", "gitdir"].map(|f| e.path().join(f)));
    for p in [config, hooks, git.join("modules")].into_iter().chain(worktrees) {
        if kind(&p).is_ok_and(|t| t.is_file() || t.is_dir()) {
            c.arg("--ro-bind").arg(&p).arg(&p);
        }
    }
}

/// Does git keep any of these? To git, they're gone when they're hidden, and a
/// commit would delete them. If it can't tell, they might be.
fn tracks(git: &Path, paths: &[&Path]) -> bool {
    match std::fs::read(git.join("index")) {
        Ok(index) => tracked(&index).is_none_or(|names| names.iter().any(|n| git_name(n).is_none_or(|n| paths.iter().any(|p| n.starts_with(p))))),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// A name in git's index, which is UTF-8 on Windows.
fn git_name(n: &[u8]) -> Option<&Path> {
    #[cfg(unix)]
    {
        Some(Path::new(std::ffi::OsStr::from_bytes(n)))
    }
    #[cfg(windows)]
    {
        std::str::from_utf8(n).ok().map(Path::new)
    }
}

/// The files in git's index, if it's a plain one. Not with git's help: that goes
/// by files that the agent can change, and it isn't in the sandbox here.
fn tracked(index: &[u8]) -> Option<Vec<&[u8]>> {
    Some(listed(index)?.into_iter().map(|(name, _)| name).collect())
}

/// Are other repos among them? `None` if it can't tell.
pub(crate) fn links(index: &[u8]) -> Option<bool> {
    Some(listed(index)?.iter().any(|(_, mode)| mode & 0o170000 == 0o160000))
}

fn listed(index: &[u8]) -> Option<Vec<(&[u8], u32)>> {
    let number = |at: usize| Some(u32::from_be_bytes(index.get(at..at + 4)?.try_into().ok()?));
    if index.get(..4)? != b"DIRC" || !matches!(number(4)?, 2 | 3) {
        return None;
    }
    let (mut names, mut at) = (vec![], 12);
    for _ in 0..number(8)? {
        let more = index.get(at + 60)? & 0x40 != 0;
        let name = at + if more { 64 } else { 62 };
        let len = index.get(name..)?.iter().position(|b| *b == 0)?;
        names.push((&index[name..name + len], number(at + 24)?));
        at += (name - at + len + 8) & !7;
    }
    // Then come extensions, up to a checksum. The lowercase ones change what's in the list.
    while index.len().checked_sub(at)? > 20 {
        if index.get(at)?.is_ascii_lowercase() {
            return None;
        }
        at += 8 + number(at + 4)? as usize;
    }
    Some(names)
}

/// Is there anything in a folder that the agent doesn't get to see?
pub(crate) fn keeps_secrets(dir: &Path) -> bool {
    std::fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
        let (p, name) = (e.path(), e.file_name());
        match e.file_type() {
            Ok(t) if t.is_dir() => is_private_dir(&name) || !skipped(&name) && keeps_secrets(&p),
            _ => is_secret_path(&p),
        }
    })
}

/// Folders of downloaded or built things: too big to look through.
fn skipped(name: &std::ffi::OsStr) -> bool {
    [".git", "node_modules", "target", ".venv", "venv"].iter().any(|d| name == *d)
}

impl Sandbox {
    pub fn detect(pref: SandboxPref, root: &Path, cache_dir: &Path, extra_ro: &[PathBuf], extra_rw: &[PathBuf], net: bool) -> Sandbox {
        let _ = std::fs::create_dir_all(cache_dir);
        Self::inspect(pref, root, cache_dir, extra_ro, extra_rw, net)
    }

    pub fn inspect(pref: SandboxPref, root: &Path, cache_dir: &Path, extra_ro: &[PathBuf], extra_rw: &[PathBuf], net: bool) -> Sandbox {
        let home = crate::config::home_dir();
        let mut ro = existing(HOME_RO.iter().map(|p| home.join(p)).chain(extra_ro.iter().cloned()));
        // One in `.local/bin` may be a link to somewhere that's hidden. Node's
        // has npm and the rest next to it: all of its folder, read-only.
        for bin in ["uv", "uvx", "node", "npm", "npx"].into_iter().filter_map(program) {
            let at = match bin.parent() {
                Some(dir) if dir.ends_with("bin") && bin.ends_with("node") => dir.parent().unwrap_or(dir).to_path_buf(),
                _ => bin,
            };
            if at.starts_with(&home) && !ro.iter().any(|r| at.starts_with(r)) {
                ro.push(at);
            }
        }
        let rw = existing(extra_rw.iter().cloned().chain([cache_dir.to_path_buf()]));
        let caches = HOME_RW.iter().map(|p| (cache_dir.join("home").join(p), home.join(p))).collect();
        let protect = existing([root.join(".git")]);
        let mut hide: Vec<PathBuf> = existing(["/home", "/mnt", "/media", "/run", "/root", LOGS].map(PathBuf::from));
        if !home.starts_with("/home") && home != Path::new("/") && home.exists() {
            hide.push(home.clone());
        }
        // Canonical paths only: bwrap resolves absolute symlinks (like
        // /var/run -> /run) against the host, not the new root.
        let mut mask: Vec<PathBuf> = ["/run/docker.sock", "/var/run/docker.sock", "/run/podman/podman.sock", "/run/containerd/containerd.sock"]
            .iter()
            .filter_map(|p| Path::new(p).real().ok())
            .filter(|p| !hide.iter().any(|h| p.starts_with(h)))
            .collect();
        mask.sort();
        mask.dedup();
        let mut sb = Sandbox {
            backend: Backend::Off,
            note: String::new(),
            root: root.to_path_buf(),
            ro,
            rw,
            protect,
            hide,
            mask,
            net,
            folders: Folders::default(),
            project: None,
            landlock: None,
            cache_dir: cache_dir.to_path_buf(),
            caches,
            bins: existing(HOME_BIN.map(|p| home.join(p))),
        };
        if root == Path::new("/") || root == home {
            sb.note = "refusing to sandbox a whole home/root folder — run ezharness inside a project folder".into();
            return sb;
        }
        let want_bwrap = matches!(pref, SandboxPref::Auto | SandboxPref::Bwrap);
        let want_landlock = matches!(pref, SandboxPref::Auto | SandboxPref::Landlock);
        if pref == SandboxPref::Off {
            sb.note = "turned off (EZHARNESS_SANDBOX=off)".into();
            return sb;
        }
        if cfg!(windows) {
            sb.note = "Windows has no sandbox: commands that may change things ask first, or the safety check answers for you in auto mode".into();
            return sb;
        }
        let mut why = Vec::new();
        if want_bwrap {
            match probe_bwrap() {
                Ok(()) => {
                    sb.backend = Backend::Bwrap;
                    sb.note = format!(
                        "bubblewrap: filesystem read-only, home hidden; writable: workspace + its own package caches; .git read-only{}",
                        if net { "" } else { "; network off" }
                    );
                    return sb;
                }
                Err(e) => why.push(format!("bwrap: {e}")),
            }
        }
        if want_landlock {
            let (ll_ro, ll_rw) = sb.landlock_paths();
            match build_landlock(&ll_ro, &ll_rw).and_then(|ll| probe_landlock(&ll).map(|_| ll)) {
                Ok(ll) => {
                    sb.note = format!("Landlock ABI v{}: reads limited to system + toolchains + workspace; writes to workspace, temp and caches{}", ll.abi, why.first().map(|e| format!(" ({e})")).unwrap_or_default());
                    sb.landlock = Some(ll);
                    sb.backend = Backend::Landlock;
                    return sb;
                }
                Err(e) => why.push(format!("landlock: {e}")),
            }
        }
        sb.note = format!("no sandbox available ({})", why.join("; "));
        sb
    }

    /// With what's private hidden in these folders (they're in `ro` and `rw`).
    pub fn with(mut self, folders: Folders) -> Self {
        self.folders = folders;
        self
    }

    /// With the workspace's folder in ezharness's home: commands use its
    /// scratchpad and skills, and for the owner the notes (see `show_project`).
    pub fn project(mut self, dir: &Path) -> Self {
        self.project = Some(dir.to_path_buf());
        if self.backend == Backend::Landlock {
            let (ro, rw) = self.landlock_paths();
            match build_landlock(&ro, &rw) {
                Ok(ll) => self.landlock = Some(ll),
                Err(e) => self.note.push_str(&format!(" (the scratchpad isn't writable: {e})")),
            }
        }
        self
    }

    /// The scratchpad and skills of the workspace.
    fn shared(&self) -> Vec<PathBuf> {
        self.project.iter().flat_map(|d| [d.join("scratch"), d.join("skills")]).collect()
    }

    /// Where the agent can change files: by its tools and commands. A program
    /// in there must not run outside the sandbox by itself (see `!jobs host`).
    /// Whatever `build` and `landlock_paths` make writable has to be in here.
    #[cfg(target_os = "linux")]
    pub fn agent_folders(&self) -> Vec<PathBuf> {
        let mut found = vec![self.root.clone(), self.cache_dir.clone()];
        found.extend(self.rw.iter().chain(&self.folders.0).chain(&self.project).cloned());
        if self.active() {
            // With bubblewrap only `own_tmp`, which is in `/tmp`.
            found.extend(["/tmp", "/var/tmp", "/dev/shm"].map(PathBuf::from));
        }
        found
    }

    /// What Landlock lets commands read, and write. It can't hide a folder in
    /// another, so of the workspace's folder only what everyone may use.
    fn landlock_paths(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let mut ro: Vec<PathBuf> = system_ro();
        ro.extend(self.ro.iter().cloned());
        let mut rw = vec![self.root.clone()];
        rw.extend(existing(["/tmp", "/var/tmp", "/dev/shm"].map(PathBuf::from)));
        rw.extend(self.rw.iter().cloned());
        rw.extend(existing(self.shared()));
        (ro, rw)
    }

    /// Does a command get to the network through a [`Wall`]?
    pub fn walled(&self) -> bool {
        self.backend == Backend::Bwrap && self.net
    }

    /// In a folder that the user picked: hide what's private, and keep what git
    /// runs (its config and hooks) as it is.
    fn guard(&self, c: &mut Command, dir: &Path) {
        let mut found = Found::default();
        self.look_in(dir, &mut found);
        // What's mounted can't be moved away, so nothing can take a repo's place.
        let repos = found.repos.iter().map(|git| git.parent().unwrap_or(git)).chain([self.root.as_path()]);
        let keep: BTreeSet<&Path> = repos.filter(|r| r.starts_with(dir)).flat_map(|r| r.ancestors().take_while(|a| *a != dir)).collect();
        for d in keep {
            c.arg("--bind").arg(d).arg(d);
        }
        for d in &found.private {
            c.arg("--tmpfs").arg(d).arg("--remount-ro").arg(d);
        }
        for f in &found.secret {
            c.arg("--ro-bind").arg("/dev/null").arg(f);
        }
        for git in &found.repos {
            let repo = git.parent().unwrap_or(git);
            let hidden: Vec<&Path> = found.private.iter().chain(&found.secret).filter_map(|p| p.strip_prefix(repo).ok()).collect();
            guard_git(c, git, !hidden.is_empty() && tracks(git, &hidden));
        }
    }

    fn look_in(&self, dir: &Path, found: &mut Found) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let (p, name) = (e.path(), e.file_name());
            let Ok(t) = e.file_type() else { continue };
            if p == self.root {
                continue;
            }
            if t.is_dir() {
                if is_private_dir(&name) {
                    found.private.push(p);
                } else if name == ".git" {
                    found.repos.push(p);
                } else if !skipped(&name) {
                    self.look_in(&p, found);
                }
            } else if is_secret_path(&p) {
                let real = p.real().unwrap_or(p);
                if real.is_file() && self.folders.has(&real) && !real.starts_with(&self.root) {
                    found.secret.push(real);
                }
            }
        }
    }

    pub fn active(&self) -> bool {
        self.backend != Backend::Off
    }

    /// A `Command` for a long-running helper (a messaging connector) that needs
    /// the network and its own `state` folder but none of the user's files.
    /// With bubblewrap: home, workspace and /tmp are hidden or private, only
    /// `state` is writable, and nothing of the environment is inherited
    /// except what the caller sets. `show` is made visible (read-only): the
    /// program itself, or the folder it needs. Other backends run it as a normal
    /// process (the caller warns about that).
    pub fn helper_command(&self, exe: &Path, args: &[String], show: &Path, state: &Path) -> Command {
        let mut c = match self.backend {
            Backend::Bwrap => {
                let mut c = Command::new("bwrap");
                c.args(["--die-with-parent", "--new-session", "--unshare-pid", "--unshare-ipc"]);
                c.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]);
                let mut hidden: Vec<&PathBuf> = self.hide.iter().collect();
                if !self.hide.iter().any(|h| self.root.starts_with(h)) {
                    hidden.push(&self.root);
                }
                for h in &hidden {
                    c.arg("--tmpfs").arg(h);
                }
                for m in &self.mask {
                    c.arg("--ro-bind").arg("/dev/null").arg(m);
                }
                for p in run_ro() {
                    c.arg("--ro-bind-try").arg(&p).arg(&p);
                }
                c.arg("--ro-bind").arg(show).arg(show);
                c.arg("--bind").arg(state).arg(state);
                for h in &hidden {
                    c.arg("--remount-ro").arg(h);
                }
                c.arg("--chdir").arg(state).arg(exe).args(args);
                c
            }
            _ => {
                let mut c = Command::new(exe);
                c.args(args).current_dir(state);
                c
            }
        };
        c.env_clear();
        c.env("PATH", "/usr/local/bin:/usr/bin:/bin").env("HOME", state);
        // Windows programs need these to find their own and to open connections.
        #[cfg(windows)]
        for k in ["PATH", "SystemRoot", "TEMP", "TMP"] {
            if let Some(v) = std::env::var_os(k) {
                c.env(k, v);
            }
        }
        for k in ["LANG", "LC_ALL", "TZ", "SSL_CERT_FILE", "SSL_CERT_DIR"] {
            if let Ok(v) = std::env::var(k) {
                c.env(k, v);
            }
        }
        c
    }

    /// A `Command` for a program of a plugin. Unlike `command`, it starts from an
    /// empty root and adds only what programs need to run: system programs and
    /// libraries, name resolution and certificates, the plugin itself
    /// (`/plugin`), and a private /tmp. Nothing is inherited from the
    /// environment. All else is what `p` grants. Only bubblewrap can do this, so
    /// without it: an error.
    pub fn confined(&self, p: &Confined) -> Result<Command, String> {
        self.confined_by(p, None)
    }

    /// The same, with `wall` as its way to the web.
    pub fn confined_by(&self, p: &Confined, wall: Option<&Wall>) -> Result<Command, String> {
        if self.backend != Backend::Bwrap && !cfg!(windows) {
            return Err(format!("plugin tools only run inside bubblewrap, and this run's sandbox is: {}", self.backend.label()));
        }
        if p.access.web && wall.is_none() {
            return Err("only MCP servers can have `web` access".into());
        }
        if (p.access.network || p.access.web) && !self.net {
            return Err("it needs the network, which is turned off for the sandbox".into());
        }
        #[cfg(windows)]
        {
            Ok(self.unsandboxed(p))
        }
        #[cfg(unix)]
        self.bwrap(p, wall)
    }

    #[cfg(unix)]
    fn bwrap(&self, p: &Confined, wall: Option<&Wall>) -> Result<Command, String> {
        let Access { read, write, network, .. } = p.access;
        let mut c = Command::new("bwrap");
        c.env_clear();
        c.args(["--die-with-parent", "--new-session", "--unshare-all"]);
        if network {
            c.arg("--share-net");
        }
        c.args(["--ro-bind", "/usr", "/usr"]);
        // Links into /usr on most systems, real folders on some.
        for d in ["/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32"] {
            match std::fs::read_link(d) {
                Ok(to) => c.arg("--symlink").arg(to).arg(d),
                Err(_) => c.args(["--ro-bind-try", d, d]),
            };
        }
        c.args(["--ro-bind-try", "/nix/store", "/nix/store"]);
        for f in [
            "alternatives", "ca-certificates", "gai.conf", "host.conf", "hosts", "ld.so.cache", "ld.so.conf", "ld.so.conf.d", "localtime", "mime.types",
            "nsswitch.conf", "pki", "protocols", "resolv.conf", "services", "ssl",
        ] {
            let p = Path::new("/etc").join(f);
            c.arg("--ro-bind-try").arg(&p).arg(&p);
        }
        c.args(["--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]);
        if let Some(dir) = p.plugin {
            c.arg("--ro-bind").arg(dir).arg("/plugin");
        }
        if let Some(data) = p.data {
            c.arg("--bind").arg(data).arg("/data");
        }
        for (from, to) in p.show {
            c.arg("--ro-bind").arg(from).arg(to);
        }
        if read || write {
            c.arg(if write { "--bind" } else { "--ro-bind" }).arg(&self.root).arg(&self.root);
        }
        if write {
            // As for shell commands: a planted hook would run outside any sandbox.
            for p in &self.protect {
                c.arg("--ro-bind").arg(p).arg(p);
            }
        }
        if read || write {
            self.hide_private(&mut c, write, p.owner);
        }
        if let Some(wall) = wall {
            wall.show(&mut c)?;
        }
        c.args(["--remount-ro", "/"]);
        let home = if p.data.is_some() { "/data" } else { "/tmp" };
        c.arg("--chdir").arg(if read || write { self.root.as_path() } else { Path::new(home) });
        c.arg("--");
        if wall.is_some() {
            c.args(Wall::bridge());
        }
        c.args(p.argv);
        let path = if p.show.is_empty() { "/usr/local/bin:/usr/bin:/bin" } else { "/opt/ezharness/bin:/usr/local/bin:/usr/bin:/bin" };
        c.env("PATH", path).env("HOME", home).env("TERM", "dumb").env("NO_COLOR", "1").env("EZHARNESS", "1");
        for k in ["LANG", "LC_ALL", "TZ"] {
            if let Ok(v) = std::env::var(k) {
                c.env(k, v);
            }
        }
        // Those with a folder may download things into it.
        #[cfg(unix)]
        let biggest_file: libc::rlim_t = if p.data.is_some() { 1 << 30 } else { 64 << 20 };
        // SAFETY: the closure runs between fork and exec and only makes
        // async-signal-safe syscalls (setsid, setrlimit).
        #[cfg(unix)]
        unsafe {
            c.pre_exec(move || {
                libc::setsid();
                let set = |what, max| libc::setrlimit(what, &libc::rlimit { rlim_cur: max, rlim_max: max });
                if set(libc::RLIMIT_CORE, 0) != 0 || set(libc::RLIMIT_FSIZE, biggest_file) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(c)
    }

    /// Windows has no sandbox: the program runs as the user, from the real
    /// folders that bubblewrap would have shown it.
    #[cfg(windows)]
    fn unsandboxed(&self, p: &Confined) -> Command {
        let argv: Vec<String> = p.argv.iter().map(|a| seen(p, a)).collect();
        let (first, rest) = argv.split_first().map(|(f, r)| (f.as_str(), r)).unwrap_or(("", &[]));
        let ext = Path::new(first).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
        let python = || program("python.exe").or_else(|| program("py.exe")).unwrap_or_else(|| "python".into());
        let mut c = match (first, ext.as_str()) {
            ("python3" | "python", _) => Command::new(python()),
            ("/bin/sh" | "sh" | "bash", _) => Command::new(crate::os::git_bash().unwrap_or_else(|| "bash".into())),
            (_, "py") => {
                let mut c = Command::new(python());
                c.arg(first);
                c
            }
            (_, "sh") => {
                let mut c = Command::new(crate::os::git_bash().unwrap_or_else(|| "bash".into()));
                c.arg(first);
                c
            }
            (_, "js" | "mjs" | "cjs") => {
                let mut c = Command::new("node");
                c.arg(first);
                c
            }
            (_, "ps1") => {
                let mut c = Command::new("powershell.exe");
                c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", first]);
                c
            }
            _ => Command::new(first),
        };
        c.args(rest);
        let Access { read, write, .. } = p.access;
        let home = p.data.map(Path::to_path_buf).unwrap_or_else(std::env::temp_dir);
        c.current_dir(if read || write { self.root.clone() } else { home });
        // As in bubblewrap, nothing of ezharness's own, like keys or what a `.env` set:
        // only what Windows programs need to find their parts and open connections.
        c.env_clear();
        for k in WINDOWS_ENV {
            if let Some(v) = std::env::var_os(k) {
                c.env(k, v);
            }
        }
        c.env("NO_COLOR", "1").env("EZHARNESS", "1").env("PYTHONUTF8", "1");
        crate::os::own_group(&mut c);
        c
    }

    /// Show what commands may use of the workspace's folder in ezharness's home
    /// (see `paths::place`): the scratchpad and skills, without the results of
    /// other conversations for others than the owner, and the owner's notes.
    /// The rest of it, like saved conversations, stays hidden with the home.
    fn show_project(&self, c: &mut Command, write: bool, owner: bool) {
        let Some(dir) = &self.project else { return };
        let bind = if write { "--bind" } else { "--ro-bind" };
        for d in self.shared() {
            if std::fs::symlink_metadata(&d).is_ok_and(|m| m.is_dir()) {
                c.arg(bind).arg(&d).arg(&d);
            }
        }
        let results = dir.join("scratch/results");
        if !owner && std::fs::symlink_metadata(&results).is_ok_and(|m| m.is_dir()) {
            c.arg("--tmpfs").arg(&results).arg("--remount-ro").arg(&results);
        }
        if owner {
            for f in crate::paths::NOTES.map(|f| dir.join(f)) {
                if std::fs::symlink_metadata(&f).is_ok_and(|m| m.is_file()) {
                    c.arg(bind).arg(&f).arg(&f);
                }
            }
        }
    }

    /// Hide the saved conversations in older `.ezharness` folders of projects
    /// (see `is_session_path`), and from others than the owner also the rest
    /// (see `is_owner_path`). Such a folder becomes a mount of its own, so it
    /// can't be moved away.
    fn hide_private(&self, c: &mut Command, write: bool, owner: bool) {
        self.show_project(c, write, owner);
        let is_dir = |d: &Path| std::fs::symlink_metadata(d).is_ok_and(|m| m.is_dir());
        let bind = if write { "--bind" } else { "--ro-bind" };
        let hide = |c: &mut Command, d: &Path| {
            c.arg("--tmpfs").arg(d).arg("--remount-ro").arg(d);
        };
        for state in self.states() {
            let (sessions, scratch, skills) = (state.join("sessions"), state.join("scratch"), state.join("skills"));
            if owner {
                c.arg(bind).arg(&state).arg(&state);
                if is_dir(&sessions) {
                    hide(c, &sessions);
                }
                continue;
            }
            c.arg("--tmpfs").arg(&state);
            for d in [&scratch, &skills] {
                if is_dir(d) {
                    c.arg(bind).arg(d).arg(d);
                }
            }
            let results = scratch.join("results");
            if is_dir(&scratch) && is_dir(&results) {
                hide(c, &results);
            }
            c.arg("--remount-ro").arg(&state);
        }
    }

    /// Older `.ezharness` folders: of the workspace, and of projects up to two
    /// folders down in it.
    fn states(&self) -> Vec<PathBuf> {
        let mut found = vec![];
        let mut level = vec![self.root.clone()];
        for depth in 0..3 {
            let mut next = vec![];
            for dir in level {
                for e in std::fs::read_dir(&dir).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
                    let name = e.file_name();
                    if name == ".ezharness" {
                        found.push(e.path());
                    } else if depth < 2 && name != ".git" && name != "node_modules" && name != "target" && next.len() < 2_000 {
                        next.push(e.path());
                    }
                }
            }
            level = next;
        }
        found
    }

    /// A `Command` that runs `script` with bash (or sh) inside the sandbox,
    /// starting in `cwd`, in its own session (no controlling terminal).
    /// `owner`: they may see their notes.
    pub fn command(&self, script: &str, cwd: &Path, owner: bool) -> Command {
        self.build(script, cwd, owner, None, false).expect("only a wall can fail")
    }

    /// The same without any network: for what ezharness runs by itself, like
    /// git, which runs what a repo's settings say.
    pub fn offline_command(&self, script: &str, cwd: &Path, owner: bool) -> Command {
        self.build(script, cwd, owner, None, true).expect("only a wall can fail")
    }

    /// The same, with the network only through `wall`.
    pub fn walled_command(&self, script: &str, cwd: &Path, owner: bool, wall: Option<&Wall>) -> Result<Command, String> {
        self.build(script, cwd, owner, wall, false)
    }

    fn build(&self, script: &str, cwd: &Path, owner: bool, wall: Option<&Wall>, offline: bool) -> Result<Command, String> {
        let shell = if Path::new("/bin/bash").exists() { "/bin/bash" } else { "/bin/sh" };
        let mut cmd = match self.backend {
            Backend::Bwrap => {
                let mut c = Command::new("bwrap");
                c.args(["--die-with-parent", "--new-session", "--unshare-pid"]);
                if !self.net || wall.is_some() || offline {
                    c.arg("--unshare-net");
                }
                c.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
                for h in &self.hide {
                    c.arg("--tmpfs").arg(h);
                }
                for m in &self.mask {
                    c.arg("--ro-bind").arg("/dev/null").arg(m);
                }
                // Not the real ones: programs outside may run what's in there.
                let tmp = own_tmp(&self.root);
                for t in ["/tmp", "/var/tmp"] {
                    match &tmp {
                        _ if !Path::new(t).is_dir() => {}
                        Some(tmp) => {
                            c.arg("--bind").arg(tmp).arg(t);
                        }
                        None => {
                            c.args(["--tmpfs", t]);
                        }
                    }
                }
                // The folders that the user picked are for the user.
                let shown = |p: &&PathBuf| owner || !self.folders.0.contains(p);
                for p in run_ro() {
                    c.arg("--ro-bind-try").arg(&p).arg(&p);
                }
                for p in self.ro.iter().filter(shown) {
                    c.arg("--ro-bind").arg(p).arg(p);
                }
                for (own, theirs) in &self.caches {
                    if std::fs::create_dir_all(own).is_ok() {
                        c.arg("--bind").arg(own).arg(theirs);
                    }
                }
                for p in self.rw.iter().filter(shown) {
                    c.arg("--bind").arg(p).arg(p);
                }
                if owner {
                    for f in &self.folders.0 {
                        self.guard(&mut c, f);
                    }
                }
                if let Some(w) = wall {
                    w.show(&mut c)?;
                }
                c.arg("--bind").arg(&self.root).arg(&self.root);
                for p in &self.protect {
                    // With the workspace in a folder that the user picked, it's like any repo there.
                    guard_git(&mut c, p, !(owner && self.folders.has(p)));
                }
                // Only in a home folder that's hidden: elsewhere there's no place to put it.
                if let Some(f) = self.cache_dir.parent().map(|d| d.join(BUNFIG)).filter(|f| f.is_file())
                    && let Ok(home) = crate::config::home_dir().real()
                    && self.hide.iter().any(|h| home.starts_with(h))
                {
                    c.arg("--ro-bind").arg(f).arg(home.join(".bunfig.toml"));
                }
                self.hide_private(&mut c, true, owner);
                // Hidden folders are empty tmpfs mounts; make them read-only
                // (after the binds above created their mount points) so writes
                // there fail loudly instead of vanishing with the sandbox.
                for h in &self.hide {
                    c.arg("--remount-ro").arg(h);
                }
                c.arg("--chdir").arg(cwd);
                if wall.is_some() {
                    c.args(Wall::bridge());
                }
                c.arg(shell).arg("-c").arg(script);
                c
            }
            _ => {
                let mut c = crate::os::shell(script);
                c.current_dir(cwd);
                c
            }
        };
        #[cfg(windows)]
        crate::os::own_group(&mut cmd);
        #[cfg(unix)]
        let ll_fd: Option<RawFd> = self.landlock.as_ref().map(|l| l.fd.as_raw_fd());
        // SAFETY: the closure runs between fork and exec and only makes
        // async-signal-safe syscalls (setsid, prctl, landlock_restrict_self).
        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(move || {
                libc::setsid();
                if let Some(fd) = ll_fd {
                    if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::syscall(libc::SYS_landlock_restrict_self, fd, 0u32) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        if self.active() {
            for k in ["SSH_AUTH_SOCK", "DBUS_SESSION_BUS_ADDRESS", "XDG_RUNTIME_DIR", "GPG_AGENT_INFO"] {
                cmd.env_remove(k);
            }
            // Downloads are kept for next time, apart from the user's own.
            cmd.env("XDG_CACHE_HOME", &self.cache_dir).env("BUN_INSTALL", self.cache_dir.join("bun"));
            if self.backend == Backend::Landlock {
                for (k, dir) in CACHE_VARS {
                    cmd.env(k, self.cache_dir.join("home").join(dir));
                }
            }
            for k in ["UV_CACHE_DIR", "BUN_INSTALL_CACHE_DIR", "BUN_INSTALL_GLOBAL_DIR", "BUN_INSTALL_BIN"] {
                cmd.env_remove(k);
            }
            // Bad packages tend to be found within days.
            if std::env::var_os("UV_EXCLUDE_NEWER").is_none() {
                cmd.env("UV_EXCLUDE_NEWER", "7 days");
            }
            let mut path: Vec<PathBuf> = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
            for d in &self.bins {
                if !path.contains(d) {
                    path.push(d.clone());
                }
            }
            if let Ok(path) = std::env::join_paths(path) {
                cmd.env("PATH", path);
            }
        }
        cmd.env("EZHARNESS_SANDBOX", self.backend.label());
        Ok(cmd)
    }

    pub fn describe(&self) -> Vec<String> {
        let show = |v: &[PathBuf]| v.iter().map(|p| crate::paths::tilde(p)).collect::<Vec<_>>().join(", ");
        let mut out = vec![format!("backend: {}", self.backend.label()), format!("why: {}", self.note)];
        let shared = self.shared();
        let scratch = if shared.is_empty() { String::new() } else { format!(", {} (scratchpad and skills)", show(&shared)) };
        match self.backend {
            Backend::Bwrap => {
                out.push(format!("writable: {} (workspace){scratch}, a /tmp of its own{}", crate::paths::tilde(&self.root), if self.rw.is_empty() { String::new() } else { format!(", {}", show(&self.rw)) }));
                out.push(format!("read-only islands: {}", if self.protect.is_empty() { "(none)".into() } else { show(&self.protect) }));
                out.push(format!("hidden: {}", show(&self.hide)));
                out.push(format!("toolchains mapped in (read-only): {}", if self.ro.is_empty() { "(none)".into() } else { show(&self.ro) }));
                out.push(format!("network: {}", if self.net { "asks about new sites" } else { "off" }));
            }
            Backend::Landlock => {
                out.push(format!("writable: {} (workspace){scratch}, /tmp, /var/tmp, /dev/shm{}", crate::paths::tilde(&self.root), if self.rw.is_empty() { String::new() } else { format!(", {}", show(&self.rw)) }));
                out.push(format!("readable: system folders + {}", if self.ro.is_empty() { "(no toolchains found)".into() } else { show(&self.ro) }));
                out.push("note: Landlock cannot make .git read-only; bwrap can".into());
            }
            Backend::Off => {
                out.push("commands run with your full user permissions — auto mode asks before each one".into());
                if cfg!(windows) {
                    out.push(NO_SANDBOX_FOR_PLUGINS.into());
                }
            }
        }
        out.push(format!("tool caches (XDG_CACHE_HOME): {}", crate::paths::tilde(&self.cache_dir)));
        if self.active() {
            out.push(format!("package caches: its own, in {}, not yours", crate::paths::tilde(&self.cache_dir.join("home"))));
        }
        out
    }
}

fn wait_ok(mut child: std::process::Child, limit: Duration) -> Result<(), String> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => return Ok(()),
            Ok(Some(s)) => {
                let mut err = String::new();
                if let Some(mut e) = child.stderr.take() {
                    use std::io::Read;
                    let _ = e.read_to_string(&mut err);
                }
                let err = err.trim().lines().next().unwrap_or("").to_string();
                return Err(if err.is_empty() { format!("probe exited with {s}") } else { err });
            }
            Ok(None) if start.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("probe timed out".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => return Err(e.to_string()),
        }
    }
}

fn probe_bwrap() -> Result<(), String> {
    let child = Command::new("bwrap")
        .args(["--die-with-parent", "--new-session", "--unshare-pid", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/mnt", "--remount-ro", "/mnt", "true"])
        .env_clear()
        // Without it, only the system folders are searched for bwrap.
        .envs(std::env::var_os("PATH").map(|p| ("PATH", p)))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { "not installed".to_string() } else { e.to_string() })?;
    wait_ok(child, Duration::from_secs(5))
}

// ─────────────────────────── Landlock ───────────────────────────

#[cfg(windows)]
fn build_landlock(_: &[PathBuf], _: &[PathBuf]) -> Result<Landlock, String> {
    Err("Landlock is only on Linux".into())
}

#[cfg(windows)]
fn probe_landlock(_: &Landlock) -> Result<(), String> {
    Err("Landlock is only on Linux".into())
}

#[cfg(unix)]
mod ll {
    pub const CREATE_RULESET_VERSION: u32 = 1;
    pub const RULE_PATH_BENEATH: libc::c_int = 1;
    pub const EXECUTE: u64 = 1 << 0;
    pub const WRITE_FILE: u64 = 1 << 1;
    pub const READ_FILE: u64 = 1 << 2;
    pub const READ_DIR: u64 = 1 << 3;
    pub const REFER: u64 = 1 << 13;
    pub const TRUNCATE: u64 = 1 << 14;
    /// Every filesystem right of Landlock ABI v1 (bits 0..=12).
    pub const ABI1: u64 = (1 << 13) - 1;
    /// Rights that make sense on a regular file (rules on files must use only these).
    pub const FILE_RIGHTS: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE;
    #[repr(C)]
    pub struct RulesetAttr {
        pub handled_access_fs: u64,
    }
    #[repr(C, packed)]
    pub struct PathBeneath {
        pub allowed_access: u64,
        pub parent_fd: i32,
    }
}

#[cfg(unix)]
pub fn landlock_abi() -> i32 {
    // SAFETY: querying the ABI version takes no pointers (NULL attr, size 0).
    unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, std::ptr::null::<ll::RulesetAttr>(), 0usize, ll::CREATE_RULESET_VERSION) as i32 }
}

#[cfg(unix)]
fn build_landlock(ro: &[PathBuf], rw: &[PathBuf]) -> Result<Landlock, String> {
    let abi = landlock_abi();
    if abi < 1 {
        return Err(format!("not supported by this kernel ({})", std::io::Error::last_os_error()));
    }
    let mut handled = ll::ABI1;
    if abi >= 2 {
        handled |= ll::REFER;
    }
    if abi >= 3 {
        handled |= ll::TRUNCATE;
    }
    let attr = ll::RulesetAttr { handled_access_fs: handled };
    // SAFETY: attr is a valid, properly sized struct for the duration of the call.
    let fd = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, &attr as *const ll::RulesetAttr, std::mem::size_of::<ll::RulesetAttr>(), 0u32) };
    if fd < 0 {
        return Err(format!("create_ruleset: {}", std::io::Error::last_os_error()));
    }
    // SAFETY: the kernel just handed us this fd; we own it.
    let fd = unsafe { OwnedFd::from_raw_fd(fd as RawFd) };
    let read = ll::READ_FILE | ll::READ_DIR | ll::EXECUTE;
    for p in ro {
        add_rule(&fd, p, read & handled)?;
    }
    for p in rw {
        add_rule(&fd, p, handled)?;
    }
    // Devices and procfs: read, plus write/truncate for /dev/null, /dev/tty and friends.
    add_rule(&fd, Path::new("/dev"), (read | ll::WRITE_FILE | ll::TRUNCATE) & handled)?;
    add_rule(&fd, Path::new("/proc"), (read | ll::WRITE_FILE) & handled)?;
    Ok(Landlock { fd, abi })
}

#[cfg(unix)]
fn add_rule(ruleset: &OwnedFd, path: &Path, access: u64) -> Result<(), String> {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else { return Ok(()) };
    // SAFETY: c is a valid NUL-terminated path.
    let pfd = unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
    if pfd < 0 {
        return Ok(()); // missing paths are simply not granted
    }
    // SAFETY: open just returned this fd.
    let pfd = unsafe { OwnedFd::from_raw_fd(pfd) };
    let is_dir = std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false);
    let access = if is_dir { access } else { access & ll::FILE_RIGHTS };
    if access == 0 {
        return Ok(());
    }
    let attr = ll::PathBeneath { allowed_access: access, parent_fd: pfd.as_raw_fd() };
    // SAFETY: attr is valid for the call; ruleset is a landlock ruleset fd.
    let r = unsafe { libc::syscall(libc::SYS_landlock_add_rule, ruleset.as_raw_fd(), ll::RULE_PATH_BENEATH, &attr as *const ll::PathBeneath, 0u32) };
    if r < 0 {
        return Err(format!("rule for {}: {}", path.display(), std::io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(unix)]
fn probe_landlock(ll: &Landlock) -> Result<(), String> {
    let fd = ll.fd.as_raw_fd();
    let mut cmd = Command::new(if Path::new("/bin/true").exists() { "/bin/true" } else { "/usr/bin/true" });
    cmd.env_clear().stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    // SAFETY: only async-signal-safe syscalls between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::syscall(libc::SYS_landlock_restrict_self, fd, 0u32) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.spawn().map_err(|e| e.to_string())?;
    wait_ok(child, Duration::from_secs(5))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn tmp_root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ezh-jail-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        d.real().unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn jail_resolves_inside_and_refuses_escapes() {
        let root = tmp_root("resolve");
        let j = Jail::new(root.clone());
        assert_eq!(j.resolve("sub").unwrap(), root.join("sub"));
        assert_eq!(j.resolve("./sub/../new.txt").unwrap(), root.join("new.txt"));
        assert_eq!(j.resolve(root.join("sub/x").to_str().unwrap()).unwrap(), root.join("sub/x"));
        assert!(j.resolve("../outside").is_err());
        assert!(j.resolve("/etc/passwd").is_err());
        assert!(j.resolve("~/.ssh/id_rsa").is_err());
        assert!(j.resolve("").is_err());
        std::os::unix::fs::symlink("/etc", root.join("etc-link")).unwrap();
        assert!(j.resolve("etc-link/passwd").is_err(), "symlink escape must be refused");
        std::os::unix::fs::symlink("/nonexistent-ezh-target", root.join("dangling")).unwrap();
        assert!(j.resolve("dangling").is_err(), "dangling symlink must be refused");
        std::os::unix::fs::symlink(root.join("sub"), root.join("inner-link")).unwrap();
        assert_eq!(j.resolve("inner-link/f").unwrap(), root.join("sub/f"));
        assert!(j.check_writable(&root.join(".git/hooks/pre-commit")).is_err());
        assert!(j.check_writable(&root.join(".GIT/hooks/pre-commit")).is_err(), "the same folder on Windows");
        assert!(j.check_writable(&root.join("src/main.rs")).is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn the_jail_lets_the_agent_use_its_scratchpad_skills_and_notes_only() {
        let base = tmp_root("project");
        let (root, dir) = (base.join("ws"), base.join("home/projects/-ws"));
        for d in [root.join("src"), dir.join("scratch/results/ours"), dir.join("scratch/results/theirs"), dir.join("skills/x"), dir.join("sessions")] {
            std::fs::create_dir_all(d).unwrap();
        }
        for f in ["MEMORY.md", "sessions/chats.json", "jobs.json", "path"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        std::os::unix::fs::symlink(dir.join("jobs.json"), root.join("jobs-link")).unwrap();
        let j = Jail::new(root.clone()).project(&dir);
        let at = |p: &str| dir.join(p).to_string_lossy().into_owned();
        for ok in ["scratch/new.txt", "scratch/results/theirs", "skills/x/SKILL.md", "MEMORY.md", "SOUL.md"] {
            assert_eq!(j.resolve(&at(ok)), Ok(dir.join(ok)), "{ok}");
        }
        for never in ["", "sessions/chats.json", "sessions", "jobs.json", "told/1/request.json", "cards/c.json", "path", "scratch/../path"] {
            assert!(j.resolve(&at(never)).is_err(), "{never}");
        }
        assert!(j.resolve("jobs-link").is_err() && j.open(&root.join("jobs-link")).is_err(), "nor through a link");
        assert!(Jail::new(root.clone()).resolve(&at("scratch/new.txt")).is_err(), "without it, it's outside");
        // Who sees what of it.
        for (rest, owner, others) in [("scratch/a", false, false), ("skills/x/SKILL.md", false, false), ("scratch/results/ours/1.txt", false, false), ("scratch/results/theirs/1.txt", false, true), ("MEMORY.md", false, true), ("jobs.json", true, true), ("told", true, true)] {
            assert_eq!((j.hides(&dir.join(rest), true, "ours"), j.hides(&dir.join(rest), false, "ours")), (owner, others), "{rest}");
        }
        assert!(!j.is_outside(&dir.join("scratch/a")) && !j.is_private(&dir.join("scratch/a")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn secrets_are_recognised() {
        for s in [".env", ".env.local", "server.pem", "id_rsa", "id_ed25519.pub", ".npmrc"] {
            assert!(is_secret_name(s), "{s}");
        }
        for s in [".env.example", "main.rs", "env.example", "key.rs"] {
            assert!(!is_secret_name(s), "{s}");
        }
        for p in ["secrets/namecheap.ini", "/w/Secrets/a/token.txt", "x/secrets/agent.env"] {
            assert!(is_secret_path(Path::new(p)), "{p}");
        }
        for p in ["secrets", "src/secrets.rs", "notes/secrets-and-sudo.md"] {
            assert!(!is_secret_path(Path::new(p)), "{p}");
        }
    }

    /// Run `script` in the sandbox and return (success, output).
    fn run_in(sb: &Sandbox, script: &str, cwd: &Path) -> (bool, String) {
        let out = sb.command(script, cwd, true).stdin(Stdio::null()).output().expect("spawn");
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr))
    }

    /// Removes its folder on drop, so a failed assertion doesn't leave
    /// test workspaces behind in `$HOME`.
    struct Cleanup(Vec<PathBuf>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for p in &self.0 {
                let _ = std::fs::remove_dir_all(p);
                let _ = std::fs::remove_file(p);
            }
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn all_that_commands_can_write_is_in_the_agents_folders() {
        let base = std::env::temp_dir().join(format!("ezh-agent-folders-{}", std::process::id()));
        let _cleanup = Cleanup(vec![base.clone()]);
        let (state, picked) = (base.join("home/projects/x"), base.join("picked"));
        for d in ["ws/.git", "ws/.ezharness/scratch", "home/cache", "home/projects/x/scratch", "home/projects/x/skills", "picked/repo/.git"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
        }
        for f in crate::paths::NOTES {
            std::fs::write(state.join(f), "x").unwrap();
        }
        let root = base.join("ws");
        let mut sb = Sandbox::detect(SandboxPref::Off, &root, &base.join("home/cache"), &[], std::slice::from_ref(&picked), true).with(Folders(vec![picked.clone()])).project(&state);
        // Only its arguments are looked at, so bubblewrap needn't be here.
        sb.backend = Backend::Bwrap;
        let mine = sb.agent_folders();
        let known = |p: &Path| mine.iter().any(|m| p.starts_with(m));
        let c = sb.command("true", &root, true);
        let args: Vec<_> = c.get_args().collect();
        let own = own_tmp(&root);
        let writable: Vec<&Path> = args.windows(2).filter(|w| w[0] == "--bind").map(|w| Path::new(w[1])).filter(|p| Some(*p) != own.as_deref()).collect();
        for p in [&root, &picked, &state.join("scratch"), &state.join("MEMORY.md")] {
            assert!(writable.contains(&p.as_path()), "{p:?} isn't in {writable:?}");
        }
        for p in writable.into_iter().chain(sb.landlock_paths().1.iter().map(PathBuf::as_path)) {
            assert!(known(p), "commands can write to {p:?}");
        }
    }

    fn check_backend(pref: SandboxPref, want: Backend) {
        let home = crate::config::home_dir();
        // The workspace must not live under /tmp (which is writable anyway).
        let root = home.join(format!(".ezh-sbx-test-{}-{}", want.label(), std::process::id()));
        let cache = std::env::temp_dir().join(format!("ezh-sbx-cache-{}-{}", want.label(), std::process::id()));
        let outside = home.join(format!(".ezh-sbx-outside-{}-{}", want.label(), std::process::id()));
        let _cleanup = Cleanup(vec![root.clone(), cache.clone(), outside.clone()]);
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let root = root.real().unwrap();
        let sb = Sandbox::detect(pref, &root, &cache, &[], &[], true);
        if sb.backend != want {
            eprintln!("skipping {want:?}: {}", sb.note);
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        let (ok, out) = run_in(&sb, "echo hi > inside.txt && cat inside.txt", &root);
        assert!(ok, "write inside workspace should work: {out}");
        let (ok, _) = run_in(&sb, "cat /etc/hostname >/dev/null || cat /etc/os-release >/dev/null", &root);
        assert!(ok, "system files should be readable");
        let (ok, _) = run_in(&sb, &format!("echo x > '{}'", outside.display()), &root);
        let leaked = outside.exists();
        let _ = std::fs::remove_file(&outside);
        assert!(!ok && !leaked, "writing outside the workspace must fail");
        if home.join(".bashrc").exists() {
            let (ok, _) = run_in(&sb, &format!("cat '{}' > /dev/null", home.join(".bashrc").display()), &root);
            assert!(!ok, "reading the user's home must fail");
        }
        // Package caches are the commands' own: what's in the user's runs when they build.
        let probe = format!("ezh-sbx-probe-{}", std::process::id());
        let theirs = home.join(".cargo/registry").join(&probe);
        let _cleanup_probe = Cleanup(vec![theirs.clone()]);
        let at = if want == Backend::Bwrap { home.join(".cargo/registry").display().to_string() } else { "$CARGO_HOME/registry".into() };
        let (ok, out) = run_in(&sb, &format!("mkdir -p \"{at}\" && echo planted > \"{at}/{probe}\""), &root);
        assert!(ok, "the commands' own cache should be writable: {out}");
        assert!(!theirs.exists(), "the user's cache must not change");
        assert!(cache.join("home/.cargo/registry").join(&probe).exists());
        // Under bubblewrap that's the commands' own; Landlock can only refuse it.
        if home.join(".cargo/registry").is_dir() {
            let (ok, _) = run_in(&sb, &format!("echo planted > '{}'", theirs.display()), &root);
            assert!((want == Backend::Bwrap || !ok) && !theirs.exists(), "the user's cache must not change");
        }
        // Nor the logs of the system and of other programs.
        let (ok, out) = run_in(&sb, &format!("ls -A {LOGS} 2>/dev/null | head -1"), &root);
        assert!(out.trim().is_empty() || !ok, "logs: {out}");
        if want == Backend::Bwrap {
            // Name lookups only through the wall: no resolver to ask.
            let socket = Path::new("/run/systemd/resolve/io.systemd.Resolve");
            if socket.exists() {
                let (ok, out) = run_in(&sb, &format!("test ! -e {} && cat /etc/resolv.conf", socket.display()), &root);
                assert!(ok && !out.trim().is_empty(), "the resolver's socket must be hidden, its settings not: {out}");
            }
            let (ok, _) = run_in(&sb, "echo evil > .git/hooks-test", &root);
            assert!(!ok && !root.join(".git/hooks-test").exists(), ".git must be read-only under bwrap");
            // Other programs' files and services stay out of reach, and commands still have a /tmp that lasts.
            let theirs = std::env::temp_dir().join(format!("ezharness-theirs-{}", std::process::id()));
            std::fs::write(&theirs, "x").unwrap();
            let script = format!("test ! -e '{}' && test ! -e /run/docker.sock && test ! -e /run/dbus && cat /etc/resolv.conf >/dev/null && echo kept > /tmp/kept", theirs.display());
            let (ok, out) = run_in(&sb, &script, &root);
            let _ = std::fs::remove_file(&theirs);
            assert!(ok, "{out}");
            assert!(run_in(&sb, "cat /tmp/kept", &root).1.contains("kept"));
            let _ = own_tmp(&root).map(std::fs::remove_dir_all);
        }
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn landlock_confines_commands() {
        check_backend(SandboxPref::Landlock, Backend::Landlock);
    }

    #[test]
    fn bwrap_confines_commands() {
        check_backend(SandboxPref::Bwrap, Backend::Bwrap);
    }
}
