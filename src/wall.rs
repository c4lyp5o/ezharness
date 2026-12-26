//! What commands can reach on the internet.
//!
//! A command in the sandbox has no network. It only has a proxy of ours, over
//! a socket, which asks the user about a site the first time, and never opens
//! the user's own machine or network. So a project with a trap in it can't
//! quietly send files away.
#[cfg(unix)]
use crate::os::Real;
#[cfg(unix)]
use std::collections::{HashMap, HashSet};
#[cfg(unix)]
use std::io::{Read, Write};
#[cfg(unix)]
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs};
#[cfg(unix)]
use crate::os::DirBuilderExt;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::io::Write;
#[cfg(unix)]
use std::path::PathBuf;
use std::path::Path;
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(unix)]
use std::sync::{Arc, Mutex, mpsc};
#[cfg(unix)]
use std::time::Duration;

/// Where the sandbox shows the socket and ezharness itself.
#[cfg(unix)]
const SHOWN: &str = "/run/ezharness";
/// The argument with which ezharness is the sandbox's end of the proxy.
pub const BRIDGE: &str = "__bridge";
/// In the sandbox's own network, so nothing else is there.
#[cfg(unix)]
const PORT: u16 = 47128;
#[cfg(unix)]
const MOST_AT_ONCE: usize = 200;
/// Packages come from here. The others that they name can be asked about.
#[cfg(unix)]
const PACKAGES: &[&str] = &["pypi.org", "files.pythonhosted.org", "registry.npmjs.org", "index.crates.io", "static.crates.io", "proxy.golang.org", "sum.golang.org"];
/// The sites that the user always allows, in ezharness's home folder.
const ALWAYS: &str = "allowed-sites";

/// The proxy of one command, until it's dropped.
#[cfg(unix)]
pub struct Wall {
    dir: PathBuf,
    questions: mpsc::Receiver<Question>,
    shared: Arc<Shared>,
}

#[cfg(unix)]
struct Question {
    host: String,
    reply: mpsc::Sender<bool>,
}

#[cfg(unix)]
struct Shared {
    /// Known to be fine, as in `matches`.
    sites: Vec<String>,
    allowed: Mutex<HashSet<String>>,
    /// Connections to sites, to end them with the command.
    open: Mutex<HashMap<usize, TcpStream>>,
    count: AtomicUsize,
    over: AtomicBool,
}

#[cfg(unix)]
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(unix)]
impl Wall {
    /// `sites`: those the user allows in their settings.
    pub fn new(home: &Path, sites: &[String]) -> Result<Wall, String> {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("ezharness-net-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let no = |e: std::io::Error| format!("couldn't set up the command's network: {e}");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(no)?;
        let listener = UnixListener::bind(dir.join("proxy")).map_err(no)?;
        let saved = std::fs::read_to_string(home.join(ALWAYS)).unwrap_or_default();
        let sites = PACKAGES.iter().map(|s| s.to_string()).chain(sites.iter().cloned()).chain(saved.lines().map(|l| l.trim().to_string())).collect();
        let shared = Arc::new(Shared { sites, allowed: Mutex::default(), open: Mutex::default(), count: AtomicUsize::new(0), over: AtomicBool::new(false) });
        let (ask, questions) = mpsc::channel();
        let sh = shared.clone();
        std::thread::spawn(move || {
            for c in listener.incoming().flatten() {
                if sh.over.load(Ordering::SeqCst) {
                    break;
                }
                if sh.count.fetch_add(1, Ordering::SeqCst) >= MOST_AT_ONCE {
                    sh.count.fetch_sub(1, Ordering::SeqCst);
                    continue;
                }
                let (sh, ask) = (sh.clone(), ask.clone());
                std::thread::spawn(move || {
                    let _ = serve(c, &sh, &ask);
                    sh.count.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        Ok(Wall { dir, questions, shared })
    }

    /// Put what the command needs in its sandbox, where there's no network.
    pub fn show(&self, c: &mut Command) -> Result<(), String> {
        let exe = program().map_err(|e| format!("ezharness's own program is gone ({e}); start ezharness again"))?;
        c.arg("--ro-bind").arg(&self.dir).arg(SHOWN).arg("--ro-bind").arg(exe).arg(format!("{SHOWN}-bridge"));
        let proxy = format!("http://127.0.0.1:{PORT}");
        for k in ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"] {
            c.env(k, &proxy);
        }
        for k in ["all_proxy", "ALL_PROXY"] {
            c.env_remove(k);
        }
        // For Node, which doesn't look at them otherwise.
        c.env("NODE_USE_ENV_PROXY", "1").env("no_proxy", "localhost,127.0.0.1,::1").env("NO_PROXY", "localhost,127.0.0.1,::1");
        Ok(())
    }

    /// The words to start a command with, in the sandbox.
    pub fn bridge() -> [String; 3] {
        [format!("{SHOWN}-bridge"), BRIDGE.into(), format!("{SHOWN}/proxy")]
    }

    /// Ask about the sites that the command waits for.
    pub fn answer(&self, mut may: impl FnMut(&str) -> bool) {
        while let Ok(q) = self.questions.try_recv() {
            let yes = lock(&self.shared.allowed).contains(&q.host) || may(&q.host);
            if yes {
                lock(&self.shared.allowed).insert(q.host);
            }
            let _ = q.reply.send(yes);
        }
    }
}

#[cfg(unix)]
impl Drop for Wall {
    fn drop(&mut self) {
        self.shared.over.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(self.dir.join("proxy"));
        for c in lock(&self.shared.open).values() {
            let _ = c.shutdown(Shutdown::Both);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A connection in `Shared::open`, for as long as it lasts: a long command can
/// make thousands, and each one there is an open file.
#[cfg(unix)]
struct Held<'a>(&'a Shared, usize);

#[cfg(unix)]
impl<'a> Held<'a> {
    fn new(sh: &'a Shared, up: &TcpStream) -> std::io::Result<Held<'a>> {
        static N: AtomicUsize = AtomicUsize::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        lock(&sh.open).insert(id, up.try_clone()?);
        Ok(Held(sh, id))
    }
}

#[cfg(unix)]
impl Drop for Held<'_> {
    fn drop(&mut self) {
        lock(&self.0.open).remove(&self.1);
    }
}

/// Windows has no sandbox to put the wall around.
#[cfg(windows)]
pub struct Wall;

#[cfg(windows)]
impl Wall {
    pub fn new(_: &Path, _: &[String]) -> Result<Wall, String> {
        Err("the network wall needs bubblewrap".into())
    }
    pub fn show(&self, _: &mut Command) -> Result<(), String> {
        Ok(())
    }
    pub fn bridge() -> [String; 3] {
        Default::default()
    }
    pub fn answer(&self, _: impl FnMut(&str) -> bool) {}
}

#[cfg(windows)]
pub fn bridge(_: &[std::ffi::OsString]) -> ! {
    std::process::exit(2)
}

/// From now on, this site is always fine.
pub fn always(home: &Path, host: &str) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(home.join(ALWAYS))?;
    writeln!(f, "{host}")
}

#[cfg(unix)]
fn program() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    // A test is a program of its own, somewhere below ezharness: where depends on cargo's version.
    let exe = if cfg!(test) { exe.ancestors().skip(1).map(|d| d.join("ezharness")).find(|p| p.is_file()).unwrap_or(exe) } else { exe };
    exe.real()
}

/// `*` is every site, and `*.example.org` those under it.
#[cfg(unix)]
fn matches(site: &str, host: &str) -> bool {
    let site = site.to_ascii_lowercase();
    site == "*" || site == host || site.strip_prefix('*').is_some_and(|end| end.starts_with('.') && host.ends_with(end))
}

/// The site and port in `example.org:443`.
#[cfg(unix)]
fn site(s: &str, port: u16) -> Option<(String, u16)> {
    let (host, port) = match s.strip_prefix('[') {
        Some(s) => {
            let (ip, rest) = s.split_once(']')?;
            ip.parse::<std::net::Ipv6Addr>().ok()?;
            (ip, if rest.is_empty() { port } else { rest.strip_prefix(':')?.parse().ok()? })
        }
        None => {
            let (host, port) = match s.split_once(':') {
                Some((h, p)) => (h, p.parse().ok()?),
                None => (s, port),
            };
            // It's shown to the user.
            (Some(host).filter(|h| h.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c)))?, port)
        }
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty() && host.len() < 254).then_some((host, port))
}

#[cfg(unix)]
fn serve(mut c: UnixStream, sh: &Shared, ask: &mpsc::Sender<Question>) -> std::io::Result<()> {
    c.set_read_timeout(Some(Duration::from_secs(60)))?;
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut b = [0];
        if c.read(&mut b)? == 0 || head.len() > 64 * 1024 {
            return Ok(());
        }
        head.push(b[0]);
    }
    c.set_read_timeout(None)?;
    let head = String::from_utf8_lossy(&head).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, target) = (first.next().unwrap_or_default(), first.next().unwrap_or_default());
    let tunnel = method.eq_ignore_ascii_case("CONNECT");
    let (at, path) = if tunnel {
        (target, "")
    } else {
        let Some(rest) = target.strip_prefix("http://") else { return refuse(c, "this only passes on requests to sites") };
        rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()))
    };
    let Some((host, port)) = site(at, if tunnel { 443 } else { 80 }) else { return refuse(c, "that isn't a site") };

    let known = || sh.sites.iter().any(|s| matches(s, &host)) || lock(&sh.allowed).contains(&host);
    if !known() {
        let (reply, answer) = mpsc::channel();
        let _ = ask.send(Question { host: host.clone(), reply });
        if !answer.recv().unwrap_or(false) {
            return refuse(c, &format!("the user didn't allow {host}"));
        }
    }
    // Only now: looking a name up tells its owner something too.
    let found: Vec<_> = match (host.as_str(), port).to_socket_addrs() {
        Ok(found) => found.collect(),
        Err(_) => return refuse(c, &format!("{host} can't be found")),
    };
    if found.iter().any(|a| crate::web::is_local(a.ip())) {
        return refuse(c, &format!("{host} is on the user's own network, which commands can't reach"));
    }
    let Some(mut up) = found.iter().find_map(|a| TcpStream::connect_timeout(a, Duration::from_secs(10)).ok()) else {
        return refuse(c, &format!("{host} can't be reached"));
    };
    let _held = Held::new(sh, &up)?;
    if sh.over.load(Ordering::SeqCst) {
        return Ok(());
    }
    if tunnel {
        c.write_all(b"HTTP/1.1 200 OK\r\n\r\n")?;
    } else {
        let path = if path.starts_with('/') { path.to_string() } else { format!("/{path}") };
        let mut ask = format!("{method} {path} HTTP/1.1\r\n");
        for l in lines.filter(|l| !l.is_empty()) {
            let name = l.split(':').next().unwrap_or_default().to_ascii_lowercase();
            if !matches!(name.as_str(), "connection" | "proxy-connection" | "proxy-authorization" | "keep-alive") {
                ask.push_str(&format!("{l}\r\n"));
            }
        }
        ask.push_str("Connection: close\r\n\r\n");
        up.write_all(ask.as_bytes())?;
    }
    let (mut c2, mut up2) = (c.try_clone()?, up.try_clone()?);
    let back = std::thread::spawn(move || {
        let _ = std::io::copy(&mut up2, &mut c2);
        let _ = c2.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut c, &mut up);
    let _ = up.shutdown(Shutdown::Write);
    let _ = back.join();
    Ok(())
}

#[cfg(unix)]
fn refuse(mut c: UnixStream, why: &str) -> std::io::Result<()> {
    let why = format!("ezharness: {why}\n");
    write!(c, "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{why}", why.len())
}

/// ezharness in the sandbox: pass connections on to the socket `args[0]`, and
/// become the program in the rest.
#[cfg(unix)]
pub fn bridge(args: &[std::ffi::OsString]) -> ! {
    let [socket, program, rest @ ..] = args else { std::process::exit(2) };
    if let Ok(l) = TcpListener::bind(("127.0.0.1", PORT)) {
        // SAFETY: this process has no other threads, so the child can go on as
        // usual. It's a grandchild, so that the program never sees it end.
        unsafe {
            let child = libc::fork();
            if child == 0 {
                if libc::fork() == 0 {
                    pass_on(&l, Path::new(socket));
                }
                libc::_exit(0);
            }
            libc::waitpid(child, std::ptr::null_mut(), 0);
        }
    } else {
        eprintln!("ezharness: the network isn't available to this command");
    }
    let e = Command::new(program).args(rest).exec();
    eprintln!("{}: {e}", program.to_string_lossy());
    std::process::exit(127)
}

#[cfg(unix)]
fn pass_on(l: &TcpListener, socket: &Path) {
    // Not the command's output, which would stay open.
    if let Ok(null) = std::fs::OpenOptions::new().read(true).write(true).open("/dev/null") {
        use std::os::fd::AsRawFd;
        for fd in 0..3 {
            // SAFETY: plain dup2(2) onto our own stdio.
            unsafe { libc::dup2(null.as_raw_fd(), fd) };
        }
    }
    for c in l.incoming().flatten() {
        let Ok(up) = UnixStream::connect(socket) else { continue };
        let (Ok(mut c2), Ok(mut up2)) = (c.try_clone(), up.try_clone()) else { continue };
        let (mut c, mut up) = (c, up);
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut c, &mut up);
            let _ = up.shutdown(Shutdown::Write);
        });
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut up2, &mut c2);
            let _ = c2.shutdown(Shutdown::Write);
        });
    }
}

/// A command with the user's own permissions: not in the sandbox.
pub fn outside(script: &str, cwd: &Path) -> Command {
    let mut c = crate::os::shell(script);
    c.current_dir(cwd).stdin(Stdio::null());
    // The agent can make folders that git takes for a repo, with settings that run programs.
    let settings = [("safe.bareRepository", "explicit"), ("core.fsmonitor", "false"), ("fetch.recurseSubmodules", "false"), ("protocol.ext.allow", "never")];
    for (i, (k, v)) in settings.iter().enumerate() {
        c.env(format!("GIT_CONFIG_KEY_{i}"), k).env(format!("GIT_CONFIG_VALUE_{i}"), v);
    }
    c.env("GIT_CONFIG_COUNT", settings.len().to_string());
    // A service doesn't have these.
    let path = std::env::var_os("PATH").unwrap_or_default();
    let more = [crate::config::home_dir().join(".local/bin")].into_iter().filter(|d| std::env::split_paths(&path).all(|p| p != *d));
    if let Ok(all) = std::env::join_paths(std::env::split_paths(&path).chain(more)) {
        c.env("PATH", all);
    }
    crate::os::own_group(&mut c);
    c
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn sites_are_read_strictly() {
        assert_eq!(site("Example.org.:8443", 443), Some(("example.org".into(), 8443)));
        assert_eq!(site("example.org", 80), Some(("example.org".into(), 80)));
        assert_eq!(site("[2606:4700::1]:443", 80), Some(("2606:4700::1".into(), 443)));
        for bad in ["", ".", "a b", "pypi.org\nok", "me@evil.org", "x:y", "[evil.org]:1", "a/b"] {
            assert_eq!(site(bad, 80), None, "{bad:?}");
        }
        assert!(matches("*.example.org", "a.example.org") && matches("*", "x.org") && matches("Pypi.org", "pypi.org"));
        assert!(!matches("*.example.org", "badexample.org") && !matches("pypi.org", "upload.pypi.org") && !matches("", "x.org"));
        assert!(!matches("*example.org", "badexample.org"));
    }

    #[test]
    fn it_asks_once_and_keeps_off_the_users_network() {
        let home = std::env::temp_dir().join(format!("ezh-wall-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        always(&home, "localhost").unwrap();
        let wall = Wall::new(&home, &[]).unwrap();
        let ask = |request: &str| {
            let mut c = UnixStream::connect(wall.dir.join("proxy")).unwrap();
            c.write_all(request.as_bytes()).unwrap();
            c.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
            let (mut got, mut asked) = (String::new(), vec![]);
            for _ in 0..100 {
                let _ = c.read_to_string(&mut got);
                if !got.is_empty() {
                    break;
                }
                wall.answer(|host| {
                    asked.push(host.to_string());
                    host == "127.0.0.1"
                });
            }
            (got, asked)
        };
        let (got, asked) = ask("CONNECT evil.invalid:443 HTTP/1.1\r\n\r\n");
        assert!(got.starts_with("HTTP/1.1 403") && got.contains("didn't allow evil.invalid") && asked == ["evil.invalid"], "{got} {asked:?}");
        // Allowed, but still the user's own machine.
        let (got, asked) = ask("GET http://127.0.0.1:1/x HTTP/1.1\r\n\r\n");
        assert!(got.contains("own network") && asked == ["127.0.0.1"], "{got}");
        for request in ["CONNECT 127.0.0.1:22 HTTP/1.1\r\n\r\n", "CONNECT localhost:22 HTTP/1.1\r\n\r\n"] {
            let (got, asked) = ask(request);
            assert!(got.contains("own network") && asked.is_empty(), "{got}");
        }
        let dir = wall.dir.clone();
        drop(wall);
        assert!(!dir.exists());
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn a_connection_that_ended_is_let_go() {
        let sh = Shared { sites: vec![], allowed: Mutex::default(), open: Mutex::default(), count: AtomicUsize::new(0), over: AtomicBool::new(false) };
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        for _ in 0..3 {
            let up = TcpStream::connect(l.local_addr().unwrap()).unwrap();
            let held = Held::new(&sh, &up).unwrap();
            assert_eq!(lock(&sh.open).len(), 1);
            drop(held);
        }
        assert!(lock(&sh.open).is_empty(), "a long command would run out of files");
    }
}
