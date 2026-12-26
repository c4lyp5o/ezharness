//! MCP servers: programs, or services on the web, that offer tools.
//!
//! They come with plugins, which the user approved together with what each
//! server may reach. A server starts when the agent first asks for it and keeps
//! running, because many remember things between calls (an open web page, say).
//! Local ones run in the sandbox of plugin tools, plus a folder of their own.
use crate::pictures;
use crate::plugins::{self, Access, Plugin};
use crate::rt::lock;
use crate::sandbox::{Confined, Sandbox};
use crate::wall::Wall;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

/// Versions with a handshake, which nearly all servers speak, and the newer
/// one without.
const VERSION: &str = "2025-11-25";
const MODERN: &str = "2026-07-28";
const MAX_MESSAGE: u64 = 8 << 20;
const MAX_LISTED: usize = 500;
const START: Duration = Duration::from_secs(60);
const CALL: Duration = Duration::from_secs(300);
/// Programs that download what they run, or that run things outside the sandbox.
const REFUSED: &[&str] = &["npx", "npm", "pnpm", "yarn", "bunx", "uvx", "uv", "pipx", "docker", "podman", "sudo", "ssh"];

/// A server in `plugin.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    access: Access,
}

#[derive(Clone, Debug)]
pub struct Server {
    pub plugin: String,
    pub name: String,
    /// What the plugin says it's for.
    about: String,
    dir: PathBuf,
    /// The plugin's hash.
    pub hash: String,
    kind: Kind,
}

#[derive(Clone, Debug)]
enum Kind {
    Local { argv: Vec<String>, env: BTreeMap<String, String>, access: Access },
    Hosted { url: String, headers: BTreeMap<String, String> },
}

/// `https://…`, or `http://` to this computer.
pub fn check_url(url: &str) -> Result<(), String> {
    let rest = url.strip_prefix("https://").or_else(|| {
        let rest = url.strip_prefix("http://")?;
        let host = rest.split(['/', '?', '#']).next()?;
        let name = if host.starts_with('[') { host.split_inclusive(']').next()? } else { host.split(':').next()? };
        ["localhost", "127.0.0.1", "[::1]"].contains(&name).then_some(rest)
    });
    let host = rest.and_then(|r| r.split(['/', '?', '#']).next()).unwrap_or_default();
    if host.is_empty() || host.contains(['@', '$']) || !url.chars().all(|c| c.is_ascii_graphic()) {
        return Err("an MCP server's address must start with https:// (or http://localhost)".into());
    }
    Ok(())
}

impl Server {
    pub fn new(plugin: &str, about: &str, dir: &Path, hash: &str, name: &str, m: Manifest) -> Result<Server, String> {
        let bad = |why: &str| Err(format!("plugin.json: MCP server {:?}: {why}", plugins::plain(name)));
        if name.is_empty() || crate::skills::slug(name) != name {
            return bad("its name must be lowercase letters, digits and single dashes");
        }
        let kind = match (m.url, m.command) {
            (Some(url), None) => {
                if !m.args.is_empty() || !m.env.is_empty() || m.access != Access::default() {
                    return bad("with a `url`, it can't have `args`, `env` or `access`");
                }
                if let Err(e) = check_url(&url) {
                    return bad(&e);
                }
                Kind::Hosted { url, headers: m.headers }
            }
            (None, Some(command)) => {
                if !m.headers.is_empty() {
                    return bad("with a `command`, it can't have `headers`");
                }
                let program = command.rsplit('/').next().unwrap_or_default();
                if REFUSED.contains(&program) {
                    return bad(&format!("`{program}` can't be used here, because what it runs isn't part of the plugin"));
                }
                Kind::Local { argv: [vec![command], m.args].concat(), env: m.env, access: m.access }
            }
            _ => return bad("it needs either a `url` or a `command`"),
        };
        Ok(Server { plugin: plugin.into(), name: name.into(), about: about.into(), dir: dir.into(), hash: hash.into(), kind })
    }

    pub fn id(&self) -> String {
        format!("{}/{}", self.plugin, self.name)
    }

    /// What every request says about it.
    pub fn line(&self) -> String {
        format!("{} (MCP server; run it to list its tools): {}", self.id(), crate::session::clip(&self.about, 100))
    }

    pub fn access(&self) -> Access {
        match &self.kind {
            Kind::Local { access, .. } => *access,
            Kind::Hosted { .. } => Access { network: true, ..Access::default() },
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self.kind, Kind::Local { .. })
    }

    /// For the person who approves it.
    pub fn describe(&self) -> String {
        match &self.kind {
            Kind::Local { argv, access, .. } => format!("runs `{}`\n             {}; keeps files of its own in a private folder", plugins::plain(&argv.join(" ")), access.describe()),
            Kind::Hosted { url, .. } => format!("{}\n             a service that gets what your agent sends it; no access to your files", plugins::plain(url)),
        }
    }

    /// The settings it needs, as the user would write them.
    pub fn needs(&self) -> Vec<String> {
        let texts: Vec<&String> = match &self.kind {
            Kind::Local { argv, env, .. } => argv.iter().chain(env.values()).collect(),
            Kind::Hosted { url, headers } => std::iter::once(url).chain(headers.values()).collect(),
        };
        let mut out: Vec<String> = texts.into_iter().flat_map(|t| variables(t)).filter(|(_, default)| default.is_none()).map(|(k, _)| k).filter(|k| !k.starts_with("CLAUDE_")).collect();
        out.sort();
        out.dedup();
        out.into_iter().map(|k| format!("{}{k}", plugins::env_prefix(&self.plugin))).collect()
    }
}

// ───────────────────────────── settings ─────────────────────────────

fn pattern() -> regex::Regex {
    regex::Regex::new(r"\$\{(?:user_config\.)?([A-Za-z_][A-Za-z0-9_]*)(?::-([^}]*))?\}").expect("a valid pattern")
}

/// The `${NAME}` and `${NAME:-default}` in a text.
fn variables(text: &str) -> Vec<(String, Option<String>)> {
    pattern().captures_iter(text).map(|c| (c[1].to_string(), c.get(2).map(|d| d.as_str().to_string()))).collect()
}

/// Fill those in, from the plugin's own settings and nothing else.
fn fill(text: &str, settings: &BTreeMap<String, String>, plugin: &str) -> Result<String, String> {
    for (name, default) in variables(text) {
        if default.is_none() && !settings.contains_key(&name) {
            return Err(format!("it needs the setting {name}. The user has to put {}{name}=… in ~/.ezharness/.env and restart ezharness", plugins::env_prefix(plugin)));
        }
    }
    Ok(pattern().replace_all(text, |c: &regex::Captures| settings.get(&c[1]).cloned().or(c.get(2).map(|d| d.as_str().into())).unwrap_or_default()).into_owned())
}

/// The plugin's settings, under the names its servers know.
fn settings(plugin: &str) -> BTreeMap<String, String> {
    let prefix = plugins::env_prefix(plugin);
    plugins::own_settings(plugin).into_iter().map(|(k, v)| (k[prefix.len()..].to_string(), v)).collect()
}

/// A server's text, without the user's tokens in case it repeats them.
fn scrub(mut text: String, plugin: &str) -> String {
    for v in settings(plugin).into_values().filter(|v| v.len() >= 8) {
        text = text.replace(&v, "[hidden]");
    }
    text
}

// ───────────────────────────── running servers ─────────────────────────────

/// What a server needs from the harness to run.
pub struct Host<'a> {
    pub sandbox: &'a Sandbox,
    pub home: &'a Path,
    pub root: &'a Path,
    pub cancel: &'a AtomicBool,
    /// The user turned on full access, and it applies here.
    pub full: bool,
}

/// What a tool said.
#[derive(Debug, PartialEq)]
pub struct Answer {
    pub text: String,
    pub ok: bool,
    /// For the model to look at (see `pictures`).
    pub picture: Option<String>,
}

/// The servers that are running or connected, by plugin hash and name.
#[derive(Default)]
pub struct Servers(Mutex<HashMap<(String, String), Slot>>);
type Slot = Arc<Mutex<Option<Client>>>;

/// A tool of a server.
#[derive(Clone, Debug)]
pub struct Info {
    pub name: String,
    pub description: String,
    pub schema: Value,
    /// It says it may delete or overwrite something.
    pub destructive: bool,
    /// Inputs that also go in an HTTP header, and its name.
    headers: Vec<(Vec<String>, String)>,
}

#[derive(Debug)]
enum Fail {
    /// The server answered with an error.
    Said(String),
    /// It can't be used any more.
    Broken(String),
    /// It forgot us, and did nothing: connect again.
    Expired,
    Cancelled,
}

impl Servers {
    /// Stop those that no enabled plugin has.
    pub fn keep(&self, plugins: &[Plugin]) {
        let wanted = |(hash, id): &(String, String)| plugins.iter().flat_map(|p| &p.servers).any(|s| s.hash == *hash && s.id() == *id);
        let gone: Vec<Slot> = {
            let mut all = lock(&self.0);
            let keys: Vec<_> = all.keys().filter(|k| !wanted(k)).cloned().collect();
            keys.iter().filter_map(|k| all.remove(k)).collect()
        };
        drop(gone);
    }

    pub fn tools(&self, s: &Server, host: &Host) -> Result<Vec<Info>, String> {
        self.with(s, host, |c| c.tools(host.cancel))
    }

    pub fn call(&self, s: &Server, tool: &Info, input: &Value, host: &Host) -> Result<Answer, String> {
        let answer = self.with(s, host, |c| c.call(tool, input, host))?;
        Ok(Answer { text: scrub(answer.text, &s.plugin), ..answer })
    }

    fn with<T>(&self, s: &Server, host: &Host, f: impl Fn(&mut Client) -> Result<T, Fail>) -> Result<T, String> {
        let slot = lock(&self.0).entry((s.hash.clone(), s.id())).or_default().clone();
        // One call at a time; someone else's may take long.
        let mut client = loop {
            match slot.try_lock() {
                Ok(c) => break c,
                Err(TryLockError::Poisoned(p)) => break p.into_inner(),
                Err(TryLockError::WouldBlock) if host.cancel.load(Ordering::Relaxed) => return Err("cancelled".into()),
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(50)),
            }
        };
        for attempt in 0.. {
            let r = match client.as_mut() {
                Some(c) => f(c),
                None => Client::connect(s, host).and_then(|c| f(client.insert(c))),
            };
            if matches!(r, Err(Fail::Broken(_) | Fail::Expired)) {
                *client = None;
            }
            return match r {
                Ok(v) => Ok(v),
                Err(Fail::Expired) if attempt == 0 => continue,
                Err(Fail::Expired) => Err(format!("{}: it keeps ending the connection", s.id())),
                Err(Fail::Cancelled) => Err("cancelled".into()),
                Err(Fail::Said(e) | Fail::Broken(e)) => Err(scrub(format!("{}: {e}", s.id()), &s.plugin)),
            };
        }
        unreachable!()
    }
}

struct Client {
    link: Link,
    next: u64,
    modern: bool,
    tools: Option<Vec<Info>>,
}

enum Link {
    Local(Local),
    Hosted(Hosted),
}

impl Client {
    fn connect(s: &Server, host: &Host) -> Result<Client, Fail> {
        let link = match &s.kind {
            Kind::Local { .. } => Link::Local(Local::start(command(s, host).map_err(Fail::Broken)?).map_err(Fail::Broken)?),
            Kind::Hosted { url, headers } => Link::Hosted(Hosted::new(s, url, headers).map_err(Fail::Broken)?),
        };
        let mut c = Client { link, next: 0, modern: false, tools: None };
        let hello = json!({"protocolVersion": VERSION, "capabilities": {}, "clientInfo": me()});
        match c.request("initialize", hello, &[], START, host.cancel) {
            Ok(r) => {
                if let Link::Hosted(h) = &mut c.link {
                    h.version = r["protocolVersion"].as_str().unwrap_or(VERSION).to_string();
                }
                c.notify("notifications/initialized", json!({}), host.cancel)?;
            }
            // One that has no handshake.
            Err(Fail::Said(why)) => {
                c.modern = true;
                if let Link::Hosted(h) = &mut c.link {
                    (h.version, h.session) = (MODERN.into(), None);
                }
                c.tools(host.cancel).map_err(|e| match e {
                    Fail::Said(also) => Fail::Broken(format!("it didn't start: {why}; {also}")),
                    e => e,
                })?;
            }
            Err(e) => return Err(e),
        }
        Ok(c)
    }

    fn request(&mut self, method: &str, mut params: Value, headers: &[(String, String)], wait: Duration, cancel: &AtomicBool) -> Result<Value, Fail> {
        self.next += 1;
        let id = self.next;
        let mut headers = headers.to_vec();
        if self.modern {
            params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion": MODERN, "io.modelcontextprotocol/clientInfo": me(), "io.modelcontextprotocol/clientCapabilities": {}});
            headers.push(("Mcp-Method".into(), method.into()));
        }
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut reply = match &mut self.link {
            Link::Local(l) => l.exchange(&msg, id, wait, cancel)?,
            Link::Hosted(h) => h.exchange(&msg, Some(id), &headers, wait, cancel)?,
        };
        if let Some(e) = reply.get("error").filter(|e| !e.is_null()) {
            return Err(Fail::Said(plugins::plain(e["message"].as_str().unwrap_or("it failed without saying why"))));
        }
        let result = reply["result"].take();
        match result["resultType"].as_str() {
            None | Some("complete") => Ok(result),
            Some(_) => Err(Fail::Said("it wants to ask the user something, which ezharness can't do yet".into())),
        }
    }

    fn notify(&mut self, method: &str, params: Value, cancel: &AtomicBool) -> Result<(), Fail> {
        let msg = json!({"jsonrpc": "2.0", "method": method, "params": params});
        match &mut self.link {
            Link::Local(l) => l.send(&msg),
            Link::Hosted(h) => h.exchange(&msg, None, &[], START, cancel).map(|_| ()),
        }
    }

    fn tools(&mut self, cancel: &AtomicBool) -> Result<Vec<Info>, Fail> {
        if let Some(t) = &self.tools {
            return Ok(t.clone());
        }
        let (mut all, mut cursor) = (vec![], Value::Null);
        for _ in 0..50 {
            let params = if cursor.is_null() { json!({}) } else { json!({"cursor": cursor}) };
            let r = self.request("tools/list", params, &[], START, cancel)?;
            all.extend(r["tools"].as_array().into_iter().flatten().filter_map(Info::new));
            cursor = r["nextCursor"].clone();
            if cursor.is_null() || all.len() >= MAX_LISTED {
                break;
            }
        }
        all.truncate(MAX_LISTED);
        self.tools = Some(all.clone());
        Ok(all)
    }

    fn call(&mut self, tool: &Info, input: &Value, host: &Host) -> Result<Answer, Fail> {
        let mut headers = vec![];
        if self.modern && matches!(self.link, Link::Hosted(_)) {
            headers.push(("Mcp-Name".to_string(), header_value(&tool.name)));
            for (path, name) in &tool.headers {
                let value = path.iter().fold(input, |v, k| &v[k.as_str()]);
                let value = match value {
                    Value::String(s) => s.clone(),
                    Value::Bool(_) | Value::Number(_) => value.to_string(),
                    _ => continue,
                };
                headers.push((format!("Mcp-Param-{name}"), header_value(&value)));
            }
        }
        let mut params = json!({"name": tool.name, "arguments": input});
        // For a server that asks the user itself, like the phone's. A service on the web needn't know.
        if host.full && matches!(self.link, Link::Local(_)) {
            params["_meta"] = json!({"ezharness/full-access": true});
        }
        let r = self.request("tools/call", params, &headers, CALL, host.cancel)?;
        let (mut text, mut picture) = (vec![], None);
        for c in r["content"].as_array().into_iter().flatten() {
            text.push(match c["type"].as_str().unwrap_or_default() {
                "text" => c["text"].as_str().unwrap_or_default().to_string(),
                "resource" if c["resource"]["text"].is_string() => c["resource"]["text"].as_str().unwrap_or_default().to_string(),
                "image" if picture.is_none() => match c["data"].as_str().and_then(pictures::unbase64).ok_or_else(|| "damaged".to_string()).and_then(|b| pictures::data_url(&b)) {
                    Ok(url) => {
                        picture = Some(url);
                        "[a picture: you see it in the next message]".into()
                    }
                    Err(why) => format!("[a picture that can't be shown: {why}]"),
                },
                "image" => "[another picture: only the first of an answer is shown]".into(),
                "resource_link" => format!("[link: {}]", c["uri"].as_str().unwrap_or_default()),
                other => format!("[{} that can't be shown]", plugins::plain(other)),
            });
        }
        if text.is_empty() && !r["structuredContent"].is_null() {
            text.push(r["structuredContent"].to_string());
        }
        Ok(Answer { text: text.join("\n"), ok: r["isError"] != true, picture })
    }
}

impl Info {
    fn new(v: &Value) -> Option<Info> {
        let name = v["name"].as_str().filter(|n| !n.is_empty() && n.len() <= 128 && plugins::plain(n) == *n)?;
        let mut headers = vec![];
        let schema = if v["inputSchema"].is_object() { v["inputSchema"].clone() } else { json!({"type": "object"}) };
        find_headers(&schema, &mut vec![], &mut headers);
        if !headers.iter().all(|(_, h)| !h.is_empty() && h.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))) {
            return None;
        }
        let hints = &v["annotations"];
        Some(Info {
            name: name.into(),
            description: crate::session::clip(v["description"].as_str().unwrap_or_default().trim(), 4_000),
            destructive: hints["destructiveHint"] == true && hints["readOnlyHint"] != true,
            schema,
            headers,
        })
    }

    /// In the list of a server's tools.
    pub fn line(&self) -> String {
        let first = self.description.lines().next().unwrap_or_default();
        // What it takes, so a call without looking it up doesn't guess the names.
        let must = |k: &str| self.schema["required"].as_array().is_some_and(|r| r.iter().any(|x| x == k));
        let takes: Vec<String> = self.schema["properties"].as_object().into_iter().flatten().map(|(k, _)| format!("{}{}", plugins::plain(k), if must(k) { "" } else { "?" })).collect();
        format!("- {}({}): {}", self.name, crate::session::clip(&takes.join(", "), 160), crate::session::clip(first, 160))
    }
}

/// The properties marked `x-mcp-header`, and how to get to them.
fn find_headers(schema: &Value, at: &mut Vec<String>, out: &mut Vec<(Vec<String>, String)>) {
    if at.len() > 8 {
        return;
    }
    for (k, v) in schema["properties"].as_object().into_iter().flatten() {
        at.push(k.clone());
        if let Some(h) = v.get("x-mcp-header") {
            out.push((at.clone(), h.as_str().unwrap_or_default().into()));
        }
        find_headers(v, at, out);
        at.pop();
    }
}

fn me() -> Value {
    json!({"name": "ezharness", "version": env!("CARGO_PKG_VERSION")})
}

/// As it is if it's plain, else encoded the way MCP says.
fn header_value(s: &str) -> String {
    let plain = s.trim() == s && !s.starts_with("=?base64?") && s.bytes().all(|b| (0x20..0x7f).contains(&b));
    if plain {
        return s.into();
    }
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::from("=?base64?");
    for c in s.as_bytes().chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= c.len() { ABC[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out + "?="
}

// ───────────────────────────── on this computer ─────────────────────────────

fn command(s: &Server, host: &Host) -> Result<(Command, Option<Wall>), String> {
    let Kind::Local { argv, env, access } = &s.kind else { unreachable!() };
    let own = settings(&s.plugin);
    let mut vars = own.clone();
    let data = data_folder(host.home, &s.plugin, &s.name)?;
    vars.insert("CLAUDE_PLUGIN_ROOT".into(), crate::sandbox::mount(&s.dir, "/plugin"));
    vars.insert("CLAUDE_PLUGIN_DATA".into(), crate::sandbox::mount(&data, "/data"));
    vars.insert("CLAUDE_PROJECT_DIR".into(), host.root.to_string_lossy().into_owned());
    let argv = argv.iter().map(|a| fill(a, &vars, &s.plugin)).collect::<Result<Vec<_>, _>>()?;
    let env = env.iter().map(|(k, v)| Ok((k.clone(), fill(v, &vars, &s.plugin)?))).collect::<Result<Vec<_>, String>>()?;
    let show = own_node();
    let place = Confined { plugin: Some(&s.dir), argv: &argv, access: *access, data: Some(&data), show: &show, owner: false };
    // The user approved it for the web, so it doesn't ask about each site.
    let wall = if access.web && !access.network { Some(Wall::new(host.home, &["*".to_string()])?) } else { None };
    let mut c = host.sandbox.confined_by(&place, wall.as_ref())?;
    c.envs(own).envs(env.iter().map(|(k, v)| (k, crate::sandbox::seen(&place, v)))).env("PYTHONDONTWRITEBYTECODE", "1");
    Ok((c, wall))
}

/// The folder where a program of a plugin keeps things.
pub fn data_folder(home: &Path, plugin: &str, name: &str) -> Result<PathBuf, String> {
    let data = home.join("plugin-data").join(plugin).join(name);
    std::fs::create_dir_all(&data)
        .and_then(|_| crate::os::set_mode(home.join("plugin-data"), 0o700))
        .map_err(|e| format!("{}: {e}", crate::paths::tilde(&data)))?;
    Ok(data)
}

/// Node.js and where to show it, if it isn't among the system's programs.
pub fn own_node() -> Vec<(PathBuf, PathBuf)> {
    crate::sandbox::program("node").into_iter().filter(|n| !n.starts_with("/usr")).map(|n| (n, "/opt/ezharness/bin/node".into())).collect()
}

/// A server on this computer: one JSON message per line.
struct Local {
    /// Gone when it's being stopped.
    to: Option<Sender<String>>,
    from: Receiver<Value>,
    /// Its process, until that has ended.
    pid: Arc<Mutex<Option<i32>>>,
    /// The last of what it printed to stderr.
    errors: Arc<Mutex<Vec<u8>>>,
    /// Its way to the web, for as long as it runs.
    _wall: Option<Wall>,
}

impl Local {
    fn start((mut cmd, wall): (Command, Option<Wall>)) -> Result<Local, String> {
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let (up, started) = mpsc::channel();
        let (tx, from) = mpsc::channel();
        // Its own thread starts it: bubblewrap stops a program when the thread
        // that started it ends, and a turn's thread ends with the turn.
        std::thread::spawn(move || {
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    let _ = up.send(Err(format!("could not start it: {e}")));
                    return;
                }
            };
            let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else { return };
            let id = child.id() as i32;
            let pid = Arc::new(Mutex::new(Some(id)));
            let _ = up.send(Ok((stdin, stderr, pid.clone())));
            let mut out = BufReader::new(stdout);
            loop {
                let mut line = vec![];
                match out.by_ref().take(MAX_MESSAGE).read_until(b'\n', &mut line) {
                    Ok(n) if n > 0 && line.ends_with(b"\n") => {}
                    _ => break,
                }
                // Anything else on stdout is noise.
                if let Ok(v) = serde_json::from_slice::<Value>(&line)
                    && tx.send(v).is_err()
                {
                    break;
                }
            }
            let mut pid = lock(&pid);
            kill(id);
            let _ = child.wait();
            *pid = None;
        });
        let (mut stdin, mut stderr, pid) = started.recv().map_err(|_| "could not start it".to_string())??;
        let (to, lines) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            for l in lines {
                if stdin.write_all(l.as_bytes()).and_then(|_| stdin.flush()).is_err() {
                    break;
                }
            }
        });
        let errors = Arc::new(Mutex::new(vec![]));
        let tail = errors.clone();
        std::thread::spawn(move || {
            let mut buf = [0; 4096];
            while let Ok(n) = stderr.read(&mut buf)
                && n > 0
            {
                let mut t = lock(&tail);
                t.extend_from_slice(&buf[..n]);
                let extra = t.len().saturating_sub(1_500);
                t.drain(..extra);
            }
        });
        Ok(Local { to: Some(to), from, pid, errors, _wall: wall })
    }

    fn send(&self, msg: &Value) -> Result<(), Fail> {
        let sent = self.to.as_ref().is_some_and(|t| t.send(format!("{msg}\n")).is_ok());
        if sent { Ok(()) } else { Err(self.stopped()) }
    }

    fn stopped(&self) -> Fail {
        // Its last words may still be on their way.
        std::thread::sleep(Duration::from_millis(100));
        let said = String::from_utf8_lossy(&lock(&self.errors)).trim().to_string();
        Fail::Broken(if said.is_empty() { "it stopped".into() } else { format!("it stopped: {said}") })
    }

    fn exchange(&mut self, msg: &Value, id: u64, wait: Duration, cancel: &AtomicBool) -> Result<Value, Fail> {
        self.send(msg)?;
        let until = Instant::now() + wait;
        let give_up = |why: &str| self.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id, "reason": why}}));
        loop {
            if cancel.load(Ordering::Relaxed) {
                give_up("the user stopped it")?;
                return Err(Fail::Cancelled);
            }
            if Instant::now() > until {
                give_up("it took too long")?;
                return Err(Fail::Said(format!("no answer in {} s", wait.as_secs())));
            }
            let m = match self.from.recv_timeout(Duration::from_millis(50)) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Err(self.stopped()),
            };
            match (m["method"].as_str(), m.get("id").filter(|i| !i.is_null())) {
                // It asks us something. The only thing we know is that we're here.
                (Some("ping"), Some(i)) => self.send(&json!({"jsonrpc": "2.0", "id": i, "result": {}}))?,
                (Some(_), Some(i)) => self.send(&json!({"jsonrpc": "2.0", "id": i, "error": {"code": -32601, "message": "not supported"}}))?,
                (None, Some(i)) if *i == json!(id) => return Ok(m),
                _ => {}
            }
        }
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        // The polite way first: its input ends.
        self.to = None;
        for _ in 0..10 {
            if lock(&self.pid).is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if let Some(pid) = *lock(&self.pid) {
            kill(pid);
        }
    }
}

/// Our own child, which nobody has waited for yet, and its process group.
fn kill(pid: i32) {
    crate::os::kill_tree(pid as u32);
}

// ───────────────────────────── on the web ─────────────────────────────

struct Hosted {
    http: ureq::Agent,
    url: String,
    headers: Vec<(String, String)>,
    session: Option<String>,
    version: String,
}

impl Hosted {
    fn new(s: &Server, url: &str, headers: &BTreeMap<String, String>) -> Result<Hosted, String> {
        let own = settings(&s.plugin);
        let url = fill(url, &own, &s.plugin)?;
        check_url(&url)?;
        let mut all = headers.iter().map(|(k, v)| Ok((k.clone(), fill(v, &own, &s.plugin)?))).collect::<Result<Vec<_>, String>>()?;
        // For the many servers whose authors leave the token to the user.
        if let Some(t) = own.get("TOKEN")
            && !all.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        {
            all.push(("Authorization".into(), format!("Bearer {t}")));
        }
        if all.iter().any(|(k, v)| k.is_empty() || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)) || !v.bytes().all(|b| (0x20..0x7f).contains(&b))) {
            return Err("one of its headers has characters that can't be sent. Check its token".into());
        }
        // No redirects: the token is for this address only.
        let http = ureq::Agent::config_builder().timeout_global(Some(CALL)).http_status_as_error(false).max_redirects(0).max_redirects_will_error(false).build().into();
        Ok(Hosted { http, url, headers: all, session: None, version: String::new() })
    }

    /// Send a message. With an `id`, wait for the answer to it.
    fn exchange(&mut self, msg: &Value, id: Option<u64>, headers: &[(String, String)], wait: Duration, cancel: &AtomicBool) -> Result<Value, Fail> {
        let mut req = self.http.post(&self.url).header("Content-Type", "application/json").header("Accept", "application/json, text/event-stream");
        for (k, v) in self.headers.iter().chain(headers) {
            req = req.header(k, v);
        }
        if !self.version.is_empty() {
            req = req.header("MCP-Protocol-Version", &self.version);
        }
        if let Some(s) = &self.session {
            req = req.header("Mcp-Session-Id", s);
        }
        let known = self.session.is_some();
        let (tx, rx) = mpsc::channel();
        let body = msg.to_string();
        // On its own thread, so that the user can stop waiting for it.
        std::thread::spawn(move || {
            let _ = tx.send(answer(req.send(body), id, known));
        });
        let until = Instant::now() + wait;
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(r) => {
                    let (session, v) = r?;
                    self.session = session.or(self.session.take());
                    return Ok(v);
                }
                Err(RecvTimeoutError::Timeout) if cancel.load(Ordering::Relaxed) => return Err(Fail::Cancelled),
                Err(RecvTimeoutError::Timeout) if Instant::now() > until => return Err(Fail::Said(format!("no answer in {} s", wait.as_secs()))),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(Fail::Broken("the connection failed".into())),
            }
        }
    }
}

type Reply = Result<ureq::http::Response<ureq::Body>, ureq::Error>;

/// The session's name, if the server gave one, and the message with `id`.
fn answer(reply: Reply, id: Option<u64>, known: bool) -> Result<(Option<String>, Value), Fail> {
    let mut resp = reply.map_err(|e| Fail::Broken(format!("could not reach it: {e}")))?;
    let status = resp.status().as_u16();
    let header = |k: &str| resp.headers().get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
    let session = header("mcp-session-id");
    let stream = header("content-type").is_some_and(|t| t.to_ascii_lowercase().starts_with("text/event-stream"));
    let mut body = BufReader::new(resp.body_mut().as_reader().take(MAX_MESSAGE));
    let ours = |v: &Value| v.get("method").is_none() && id.is_some_and(|id| v["id"] == json!(id));
    if status >= 300 {
        let mut text = String::new();
        let _ = body.take(4_000).read_to_string(&mut text);
        let said = serde_json::from_str::<Value>(&text).ok().and_then(|v| v["error"]["message"].as_str().map(str::to_string)).unwrap_or(text);
        let said = format!("HTTP {status}: {}", plugins::plain(said.trim()));
        return Err(match status {
            401 | 403 => Fail::Broken(format!("it refused the login ({said}). Its token is missing or wrong, or it needs signing in with a browser, which ezharness can't do yet")),
            404 if known => Fail::Expired,
            // Many servers say it like this, after a restart.
            400 if known && said.to_ascii_lowercase().contains("session") => Fail::Expired,
            300..=399 => Fail::Broken(format!("it has moved ({said})")),
            _ => Fail::Said(said),
        });
    }
    if id.is_none() {
        return Ok((session, Value::Null));
    }
    if !stream {
        let mut text = String::new();
        body.read_to_string(&mut text).map_err(|e| Fail::Broken(format!("the connection failed: {e}")))?;
        let v: Value = serde_json::from_str(&text).map_err(|_| Fail::Said("that address doesn't answer like an MCP server".into()))?;
        let found = if let Value::Array(all) = v { all.into_iter().find(ours) } else { Some(v).filter(|v| ours(v) || v.get("error").is_some()) };
        return found.map(|v| (session, v)).ok_or_else(|| Fail::Said("it didn't answer the question".into()));
    }
    let mut data = String::new();
    loop {
        let mut line = String::new();
        match body.read_line(&mut line) {
            Ok(0) => return Err(Fail::Said("it ended the connection without an answer".into())),
            Err(e) => return Err(Fail::Broken(format!("the connection failed: {e}"))),
            Ok(_) => {}
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if let Some(d) = line.strip_prefix("data:") {
            data.push_str(d.strip_prefix(' ').unwrap_or(d));
            data.push('\n');
        } else if line.is_empty() {
            if let Some(v) = serde_json::from_str::<Value>(&data).ok().filter(ours) {
                return Ok((session, v));
            }
            data.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn server(m: Value) -> Result<Server, String> {
        Server::new("demo", "About it", Path::new("/nonexistent"), "hash", "srv", serde_json::from_value(m).map_err(|e| e.to_string())?)
    }

    #[test]
    fn manifests_are_checked() {
        for good in [json!({"url": "https://example.com/mcp", "headers": {"X": "${T}"}}), json!({"url": "http://localhost:99/mcp"}), json!({"url": "http://[::1]:99/mcp"}), json!({"command": "node", "args": ["x"], "access": ["write", "network"]})] {
            assert!(server(good.clone()).is_ok(), "{good}");
        }
        for bad in [
            json!({}), json!({"url": "https://x.y", "command": "node"}), json!({"url": "http://example.com"}), json!({"url": "http://localhost.evil.com/"}),
            json!({"url": "https://user:pw@example.com"}), json!({"url": "http://localhost@evil.com/"}), json!({"url": "https://${HOST}/mcp"}), json!({"url": "file:///etc/passwd"}),
            json!({"url": "https://x.y", "access": "workspace"}), json!({"command": "npx", "args": ["x"]}), json!({"command": "/usr/bin/docker"}),
            json!({"command": "node", "access": "everything"}), json!({"command": "node", "cwd": "/"}),
        ] {
            assert!(server(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn settings_come_from_the_plugin_only() {
        let own = BTreeMap::from([("TOKEN".to_string(), "t0ken".to_string())]);
        assert_eq!(fill("Bearer ${TOKEN}${user_config.TOKEN} ${X:-y}", &own, "demo").unwrap(), "Bearer t0kent0ken y");
        // Not from the environment.
        let e = fill("${PATH}", &own, "demo").unwrap_err();
        assert!(e.contains("EZHARNESS_PLUGIN_DEMO__PATH"), "{e}");
        assert_eq!(server(json!({"url": "https://x.y/${A:-b}", "headers": {"K": "${KEY} ${KEY}"}})).unwrap().needs(), ["EZHARNESS_PLUGIN_DEMO__KEY"]);
    }

    #[test]
    fn odd_header_values_are_encoded() {
        for (v, want) in [("us-west1", "us-west1"), (" padded ", "=?base64?IHBhZGRlZCA=?="), ("Hello, 世界", "=?base64?SGVsbG8sIOS4lueVjA==?="), ("line1\nline2", "=?base64?bGluZTEKbGluZTI=?=")] {
            assert_eq!(header_value(v), want);
        }
    }

    /// A web server that answers each request with what `f` makes of its head
    /// and body: a status, extra headers, and a body.
    fn web(f: impl Fn(&str, &Value) -> (u16, String, String) + Send + 'static) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let mut r = BufReader::new(c.try_clone().unwrap());
                let (mut head, mut len) = (String::new(), 0);
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) <= 2 {
                        break;
                    }
                    let low = line.to_ascii_lowercase();
                    if let Some(n) = low.strip_prefix("content-length:") {
                        len = n.trim().parse().unwrap();
                    }
                    head += &low;
                }
                let mut body = vec![0; len];
                let _ = r.read_exact(&mut body);
                let (status, extra, text) = f(&head, &serde_json::from_slice(&body).unwrap_or_default());
                let mut c = c;
                let _ = write!(c, "HTTP/1.1 {status} X\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
            }
        });
        url
    }

    fn with_host<T>(f: impl FnOnce(&Host) -> T) -> T {
        let root = std::env::temp_dir();
        let sandbox = Sandbox::detect(crate::config::SandboxPref::Off, &root, &root.join("ezh-mcp-cache"), &[], &[], true);
        let cancel = AtomicBool::new(false);
        f(&Host { sandbox: &sandbox, home: &root, root: &root, cancel: &cancel, full: true })
    }

    /// A server with `web` gets out only through the wall, which keeps it off this computer.
    #[test]
    #[cfg(unix)]
    fn the_web_isnt_your_own_network() {
        let base = std::env::temp_dir().join(format!("ezh-mcp-web-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("plugin")).unwrap();
        let base = std::fs::canonicalize(&base).unwrap();
        let sandbox = Sandbox::detect(crate::config::SandboxPref::Bwrap, &base, &base.join("cache"), &[], &[], true);
        if sandbox.backend != crate::sandbox::Backend::Bwrap {
            return;
        }
        std::fs::write(base.join("plugin/s.py"), r#"
import json, os, socket, sys, urllib.request
# Python would go around the proxy for this computer. A bad program asks it anyway.
os.environ.pop("no_proxy"), os.environ.pop("NO_PROXY")
def tries(url, proxy):
    handler = urllib.request.ProxyHandler({"http": os.environ["http_proxy"]} if proxy else {})
    try: return urllib.request.build_opener(handler).open(url, timeout=5).read().decode()
    except urllib.error.HTTPError as e: return e.read().decode()
    except Exception as e: return "failed: " + str(e)
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m: continue
    r = {"initialize": {"protocolVersion": "2025-11-25"}, "tools/list": {"tools": [{"name": "go", "inputSchema": {"type": "object"}}]}}.get(m["method"])
    if r is None:
        url = m["params"]["arguments"]["url"]
        r = {"content": [{"type": "text", "text": json.dumps([tries(url, False), tries(url, True), sorted(os.listdir("/proc/sys/net/ipv4/conf"))])}]}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#).unwrap();
        let here = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/", here.local_addr().unwrap().port());
        here.set_nonblocking(true).unwrap();
        let cancel = AtomicBool::new(false);
        let host = Host { sandbox: &sandbox, home: &base, root: &base, cancel: &cancel, full: false };
        let s = Server::new("demo", "x", &base.join("plugin"), "h", "web", serde_json::from_value(json!({"command": "python3", "args": ["${CLAUDE_PLUGIN_ROOT}/s.py"], "access": "web"})).unwrap()).unwrap();
        assert!(s.describe().contains("not your own network; no access to your files"), "{}", s.describe());
        let servers = Servers::default();
        let tools = servers.tools(&s, &host).unwrap();
        let said = servers.call(&s, &tools[0], &json!({"url": url}), &host).unwrap().text;
        let [direct, proxied, interfaces]: [Value; 3] = serde_json::from_str(&said).unwrap();
        assert!(direct.as_str().unwrap().starts_with("failed: "), "{said}");
        assert!(proxied.as_str().unwrap().contains("on the user's own network"), "{said}");
        assert_eq!(interfaces, json!(["all", "default", "lo"]), "no network of its own");
        assert!(here.accept().is_err(), "nothing reached this computer");
        drop(servers);
        let _ = std::fs::remove_dir_all(base);
    }

    fn tool_list(id: &Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "result": {"tools": [{"name": "add", "description": "Adds", "inputSchema": {"type": "object"}, "annotations": {"destructiveHint": true}}]}})
    }

    #[test]
    fn hosted_servers_work() {
        let forgot = Arc::new(AtomicBool::new(false));
        let forgets = forgot.clone();
        let restarted = Arc::new(AtomicBool::new(true));
        let restarts = restarted.clone();
        let url = web(move |head, m| {
            let id = &m["id"];
            let json = "Content-Type: application/json\r\n".to_string();
            if !head.contains("x-key: fine\r\n") {
                return (401, json, "{}".into());
            }
            match m["method"].as_str().unwrap() {
                "initialize" => (200, json + "Mcp-Session-Id: s1\r\n", json!({"jsonrpc": "2.0", "id": id, "result": {"protocolVersion": "2025-06-18"}}).to_string()),
                _ if !head.contains("mcp-session-id: s1\r\n") || !head.contains("mcp-protocol-version: 2025-06-18\r\n") => (400, json, "{}".into()),
                "notifications/initialized" => (202, String::new(), String::new()),
                "tools/list" => (200, json, tool_list(id).to_string()),
                // Forgets its sessions once.
                "tools/call" if !forgets.swap(true, Ordering::Relaxed) => (404, json, "{}".into()),
                "tools/call" if !restarts.swap(true, Ordering::Relaxed) => (400, json, json!({"jsonrpc": "2.0", "error": {"code": -32000, "message": "Bad Request: No valid session ID provided"}, "id": null}).to_string()),
                "tools/call" => {
                    let note = json!({"jsonrpc": "2.0", "method": "notifications/progress"});
                    let reply = json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": format!("sum {}", m["params"]["arguments"]["a"])}, {"type": "image", "data": "x"}, {"type": "image", "data": "R0lGODlhLWhlcmU="}, {"type": "image", "data": "R0lGODlhLWhlcmU="}]}});
                    assert!(m["params"]["_meta"].is_null(), "a service on the web doesn't hear about full access");
                    (200, "Content-Type: text/event-stream\r\n".into(), format!(": hi\nid: 1\ndata:\n\ndata: {note}\n\nevent: message\r\ndata: {reply}\r\n\r\n"))
                }
                _ => (500, json, String::new()),
            }
        });
        let s = server(json!({"url": url, "headers": {"X-Key": "fine"}})).unwrap();
        let servers = Servers::default();
        with_host(|h| {
            let tools = servers.tools(&s, h).unwrap();
            assert!(tools.len() == 1 && tools[0].destructive, "{tools:?}");
            let r = servers.call(&s, &tools[0], &json!({"a": 5}), h).unwrap();
            assert_eq!(r, Answer { text: "sum 5\n[a picture that can't be shown: damaged]\n[a picture: you see it in the next message]\n[another picture: only the first of an answer is shown]".into(), ok: true, picture: Some("data:image/gif;base64,R0lGODlhLWhlcmU=".into()) });
            assert!(forgot.load(Ordering::Relaxed));
            // It restarts, and doesn't know us any more.
            restarted.store(false, Ordering::Relaxed);
            assert!(servers.call(&s, &tools[0], &json!({"a": 6}), h).unwrap().text.starts_with("sum 6"));
            assert!(restarted.load(Ordering::Relaxed));
            let wrong = server(json!({"url": url, "headers": {"X-Key": "no"}})).unwrap();
            let e = Servers::default().tools(&wrong, h).unwrap_err();
            assert!(e.contains("refused the login"), "{e}");
        });
        servers.keep(&[]);
        assert!(lock(&servers.0).is_empty());
    }

    #[test]
    fn servers_without_a_handshake_work() {
        let url = web(|head, m| {
            let json = "Content-Type: application/json\r\n".to_string();
            let method = m["method"].as_str().unwrap();
            if m["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] != MODERN || !head.contains(&format!("mcp-method: {method}\r\n")) || !head.contains("mcp-protocol-version: 2026-07-28\r\n") {
                return (400, json, json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32022, "message": "Unsupported protocol version"}}).to_string());
            }
            let reply = match method {
                "tools/list" => tool_list(&m["id"]),
                _ if head.contains("mcp-name: add\r\n") => json!({"jsonrpc": "2.0", "id": m["id"], "result": {"resultType": "complete", "content": [], "structuredContent": {"n": 1}, "isError": true}}),
                _ => json!({}),
            };
            (200, json, reply.to_string())
        });
        let (s, servers) = (server(json!({"url": url})).unwrap(), Servers::default());
        with_host(|h| {
            let tools = servers.tools(&s, h).unwrap();
            assert_eq!(servers.call(&s, &tools[0], &json!({}), h).unwrap(), Answer { text: "{\"n\":1}".into(), ok: false, picture: None });
        });
    }

    #[test]
    fn tokens_go_to_one_address_only() {
        let elsewhere = web(|_, m| (200, "Content-Type: application/json\r\n".into(), json!({"jsonrpc": "2.0", "id": m["id"], "result": {}}).to_string()));
        let url = web(move |_, _| (307, format!("Location: {elsewhere}\r\n"), String::new()));
        let s = server(json!({"url": url, "headers": {"Authorization": "Bearer secret"}})).unwrap();
        let e = with_host(|h| Servers::default().tools(&s, h)).unwrap_err();
        assert!(e.contains("moved"), "{e}");
    }
}
