//! Opt-in loopback frontend for the same owner conversation used by the terminal.
mod markdown;
use crate::config::{AiConfig, Mode};
use crate::conv::Conversation;
use crate::diff::DiffLine;
use crate::llm::{Approval, Decision, Ev, Question};
use crate::rt::{Runtime, lock};
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use crate::os::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::Duration;
use tiny_http::{Header, Method, Request, Response, Server};

const PREVIEW_BYTES: u64 = 3 * 1024 * 1024;
const DOWNLOAD_BYTES: u64 = 4 * 1024 * 1024;
const PROMPT_BYTES: u64 = 128 * 1024;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn interrupt(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

struct Launcher(PathBuf);

impl Launcher {
    fn new(port: u16, url: &str) -> io::Result<Self> {
        let path =
            std::env::temp_dir().join(format!("ezharness-web-{}-{port}", std::process::id()));
        std::fs::DirBuilder::new().mode(0o700).create(&path)?;
        let launcher = Self(path);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(launcher.0.join("open.html"))?;
        write!(
            file,
            r#"<!doctype html><title>Open ezharness</title><meta name="referrer" content="no-referrer"><meta http-equiv="refresh" content="0;url={url}"><a href="{url}">Open ezharness</a>"#
        )?;
        Ok(launcher)
    }
}

impl Drop for Launcher {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0.join("open.html"));
        let _ = std::fs::remove_dir(&self.0);
    }
}

pub struct PublicOrigin {
    origin: String,
    host: String,
}

impl PublicOrigin {
    pub fn parse(value: &str) -> Result<Self, String> {
        let invalid = || "--public-origin needs an HTTPS origin like https://ezharness.example.com".to_owned();
        let value = value.strip_suffix('/').unwrap_or(value);
        let uri = value.parse::<ureq::http::Uri>().map_err(|_| invalid())?;
        let authority = uri.authority().ok_or_else(invalid)?;
        if value.strip_prefix("https://") != Some(authority.as_str()) {
            return Err(invalid());
        }
        let name = authority.host();
        let port = authority.port_u16();
        let suffix = authority.as_str().strip_prefix(name).ok_or_else(invalid)?;
        if !suffix.is_empty() && (port.is_none() || !suffix.starts_with(':')) {
            return Err(invalid());
        }
        let mut host = if let Some(ip) = name.strip_prefix('[').and_then(|n| n.strip_suffix(']')) {
            format!("[{}]", ip.parse::<Ipv6Addr>().map_err(|_| invalid())?)
        } else if let Ok(ip) = name.parse::<Ipv4Addr>() {
            ip.to_string()
        } else {
            let domain = name.strip_suffix('.').unwrap_or(name);
            let valid_label = |label: &str| {
                !label.is_empty() && label.len() <= 63
                    && !label.starts_with('-') && !label.ends_with('-')
                    && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            };
            let last = domain.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
            let numeric = last.bytes().all(|b| b.is_ascii_digit())
                || last.strip_prefix("0x").is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()));
            // Browsers can reserialize numeric hostnames as IPv4 addresses.
            if domain.len() > 253 || !domain.split('.').all(valid_label) || numeric
            {
                return Err(invalid());
            }
            name.to_ascii_lowercase()
        };
        if let Some(port) = port.filter(|p| *p != 443) {
            host.push_str(&format!(":{port}"));
        }
        Ok(Self { origin: format!("https://{host}"), host })
    }
}

pub fn run(cfg: AiConfig, rt: Arc<Runtime>, mode: Mode, listen: Option<SocketAddr>, public: Option<PublicOrigin>) -> Result<(), String> {
    let mut instance = [0; 16];
    crate::os::random(&mut instance).map_err(|e| e.to_string())?;
    let server_id = format!("{:032x}", u128::from_be_bytes(instance));
    // Configuration has already filtered out workspace-provided EZHARNESS_* settings.
    let invalid = || "EZHARNESS_WEB_ACCESS_KEY must be a 64-character hexadecimal key".to_owned();
    let configured = std::env::var_os("EZHARNESS_WEB_ACCESS_KEY")
        .map(|value| value.into_string().map_err(|_| invalid()))
        .transpose()?;
    let fixed_key = configured.as_deref().map(str::trim).filter(|value| !value.is_empty());
    let key: String = if let Some(value) = fixed_key {
        if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        value.to_ascii_lowercase()
    } else {
        let mut random = [0; 32];
        crate::os::random(&mut random).map_err(|e| e.to_string())?;
        random.iter().map(|b| format!("{b:02x}")).collect()
    };
    let bind = listen.unwrap_or((Ipv4Addr::LOCALHOST, if public.is_some() { 8765 } else { 0 }).into());
    let server = Server::http(bind).map_err(|e| format!("can't listen on {bind}: {e}"))?;
    let addr = server.server_addr().to_ip().expect("TCP listener");
    // On this computer only the exact address is accepted, which keeps other sites out.
    // Over the network the key is the only way in, so any name for this computer will do.
    let host = (!listen.is_some_and(|l| !l.ip().is_loopback())).then(|| addr.to_string());
    let auth = format!("Bearer {key}");
    let local = if addr.ip().is_unspecified() {
        SocketAddr::from((if addr.is_ipv4() { IpAddr::V4(Ipv4Addr::LOCALHOST) } else { IpAddr::V6(Ipv6Addr::LOCALHOST) }, addr.port()))
    } else {
        addr
    };
    let origin = public.as_ref().map_or_else(|| format!("http://{local}"), |p| p.origin.clone());
    let launcher = Launcher::new(addr.port(), &format!("{origin}/#{key}")).map_err(|e| e.to_string())?;
    unsafe {
        libc::signal(libc::SIGINT, interrupt as *const () as libc::sighandler_t);
    }
    println!("Open this file in your browser:");
    println!("{}", launcher.0.join("open.html").display());
    println!("Leave this terminal running. Press Ctrl+C here to stop the browser server.");
    if let Some(public) = &public {
        println!("Public URL: {}/", public.origin);
    }
    if host.is_none() && public.is_none() {
        println!("\nListening on {addr} without encryption. Open one of these addresses on a network you trust.");
        if fixed_key.is_some() {
            println!("Enter the access key from your profile to connect.");
        } else {
            println!("Keep these private links to yourself. They include the access key.");
        }
        for ip in addresses(addr) {
            let at = SocketAddr::from((ip, addr.port()));
            if fixed_key.is_some() {
                println!("  http://{at}/");
            } else {
                println!("  http://{at}/#{key}");
            }
        }
    }
    let (tx, events) = mpsc::channel();
    let mut app = App::new(cfg, rt, mode, server_id);
    app.conv.ctl.host_ui = host.is_some() && public.is_none();
    loop {
        for event in events.try_iter().take(128) {
            app.event(event);
        }
        if STOP.load(Ordering::Relaxed) {
            if !app.busy {
                return Ok(());
            }
            app.conv.ctl.cancel.store(true, Ordering::Relaxed);
            app.approval = None;
            app.question = None;
            std::thread::sleep(Duration::from_millis(35));
            continue;
        }
        let Some(request) = server
            .recv_timeout(Duration::from_millis(35))
            .map_err(|e| e.to_string())?
        else {
            continue;
        };
        serve(request, &mut app, host.as_deref(), public.as_ref(), &auth, &tx);
    }
}

fn serve(mut req: Request, app: &mut App, host: Option<&str>, public: Option<&PublicOrigin>, auth: &str, tx: &mpsc::Sender<Ev>) {
    let header = |name| {
        req.headers()
            .iter()
            .find(|h| h.field.equiv(name))
            .map(|h| h.value.as_str())
    };
    // The configured origin is authoritative. Proxy metadata is client-controlled unless separately trusted.
    let allowed = header("Host").is_some_and(|name| {
        if let Some(public) = public {
            name.eq_ignore_ascii_case(&public.host)
                && header("Origin").is_none_or(|origin| origin == public.origin)
        } else {
            host.is_none_or(|host| name == host)
                && header("Origin").is_none_or(|origin| origin == format!("http://{name}"))
        }
    });
    if !allowed {
        return send_json(
            req,
            403,
            json!({"error": if public.is_some() {
                "Open the configured public URL to use this interface."
            } else {
                "This interface is available from its local URL."
            }}),
        );
    }
    let asset: Option<(&str, &[u8])> = match (req.method(), req.url()) {
        (&Method::Get, "/") => Some((
            "text/html; charset=utf-8",
            include_bytes!("web_ui/index.html"),
        )),
        (&Method::Get, "/style.css") => Some((
            "text/css; charset=utf-8",
            include_bytes!("web_ui/style.css"),
        )),
        (&Method::Get, "/app.js") => Some((
            "text/javascript; charset=utf-8",
            include_bytes!("web_ui/app.js"),
        )),
        (&Method::Get, "/theme.js") => Some((
            "text/javascript; charset=utf-8",
            include_bytes!("web_ui/theme.js"),
        )),
        (&Method::Get, "/font/public-sans-latin.woff2") => Some((
            "font/woff2",
            include_bytes!("web_ui/font/public-sans-latin.woff2"),
        )),
        (&Method::Get, "/font/public-sans-latin-ext.woff2") => Some((
            "font/woff2",
            include_bytes!("web_ui/font/public-sans-latin-ext.woff2"),
        )),
        (&Method::Get, "/font/OFL.txt") => Some((
            "text/plain; charset=utf-8",
            include_bytes!("web_ui/font/OFL.txt"),
        )),
        _ => None,
    };
    if let Some((mime, body)) = asset {
        return send(req, 200, mime, body.to_owned());
    }
    if !header("Authorization").is_some_and(|given| same(given.as_bytes(), auth.as_bytes())) {
        return send_json(
            req,
            401,
            json!({"error":"Open the browser launcher printed by ezharness to connect."}),
        );
    }
    let result = match (req.method(), req.url()) {
        (&Method::Get, "/api/state") => Ok(app.snapshot()),
        (&Method::Get, path) if path.starts_with("/api/artifacts/") => {
            let artifact = &path["/api/artifacts/".len()..];
            if let Some((session, name)) = artifact
                .strip_suffix("/download")
                .and_then(|p| p.split_once('/'))
            {
                let download = app.download(session, name);
                return match download {
                    Ok(bytes) => send(req, 200, "application/octet-stream", bytes),
                    Err(error) => send_json(req, 400, json!({"error":error})),
                };
            }
            app.preview(artifact)
        }
        (&Method::Post, "/api/action") => {
            let mut body = Vec::new();
            if req.body_length().is_none_or(|n| n as u64 > PROMPT_BYTES)
                || req
                    .as_reader()
                    .take(PROMPT_BYTES + 1)
                    .read_to_end(&mut body)
                    .is_err()
            {
                return send_json(
                    req,
                    400,
                    json!({"error":"The request is missing or too large."}),
                );
            }
            let Ok(action) = serde_json::from_slice::<Value>(&body) else {
                return send_json(req, 400, json!({"error": "Invalid request."}));
            };
            if action.get("server_id").is_some_and(|id| id.as_str() != Some(app.server_id.as_str())) {
                return send_json(req, 409, json!({"error": "Server restarted. Reopen your session."}));
            }
            match app.action(&action, tx) {
                Ok(()) => Ok(app.snapshot()),
                Err(error) => {
                    // The page shows the status with each poll, so it would replace the error.
                    app.status = error.clone();
                    Err(error)
                }
            }
        }
        _ => return send_json(req, 404, json!({"error":"Page not found."})),
    };
    match result {
        Ok(body) => send_json(req, 200, body),
        Err(error) => send_json(req, 400, json!({"error":error})),
    }
}

fn send_json(req: Request, status: u16, body: Value) {
    send(
        req,
        status,
        "application/json; charset=utf-8",
        body.to_string(),
    );
}

fn send(req: Request, status: u16, mime: &str, body: impl Into<Vec<u8>>) {
    let mut response = Response::from_data(body).with_status_code(status);
    for (key, value) in [
        ("Content-Type", mime),
        ("Cache-Control", "no-store"),
        ("Referrer-Policy", "no-referrer"),
        ("X-Content-Type-Options", "nosniff"),
        (
            "Content-Security-Policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        ),
    ] {
        response.add_header(Header::from_bytes(key, value).expect("valid response header"));
    }
    let _ = req.respond(response);
}

struct App {
    server_id: String,
    release_id: Option<String>,
    conv: Conversation,
    busy: bool,
    partial: String,
    /// Where the reply that's being written starts in it: a retry takes back only that.
    partial_from: usize,
    /// Replies as HTML, by the hash of their text: the page asks several times a second.
    rendered: std::cell::RefCell<std::collections::HashMap<u64, Value>>,
    status: String,
    activity: Vec<Value>,
    approval: Option<(u64, Approval)>,
    question: Option<(u64, Question)>,
    interaction_id: u64,
}

impl App {
    fn new(cfg: AiConfig, rt: Arc<Runtime>, mode: Mode, server_id: String) -> Self {
        let status = rt.notices.join("\n");
        Self {
            server_id,
            release_id: crate::paths::installed_release_id(),
            conv: Conversation::new(cfg, rt, mode),
            busy: false,
            partial: String::new(),
            partial_from: 0,
            rendered: Default::default(),
            status,
            activity: vec![],
            approval: None,
            question: None,
            interaction_id: 0,
        }
    }

    fn action(&mut self, action: &Value, tx: &mpsc::Sender<Ev>) -> Result<(), String> {
        let value = action["value"].as_str().unwrap_or_default();
        match action["action"].as_str() {
            Some("stop") if self.busy => {
                self.conv.ctl.cancel.store(true, Ordering::Relaxed);
                self.approval = None;
                self.question = None;
                self.status = "Stopping…".into();
                return Ok(());
            }
            Some("revoke_admin") => { self.conv.ctl.revoke_admin(); return Ok(()); }
            Some("approve" | "approve_session" | "deny")
                if self
                    .approval
                    .as_ref()
                    .is_some_and(|(id, _)| action["id"].as_u64() == Some(*id)) =>
            {
                let (_, approval) = self.approval.take().expect("pending approval");
                let decision = if action["action"] == "approve_session" && approval.title == crate::tools::ADMIN && approval.always.is_some() {
                    Decision::Always
                } else if action["action"] == "approve" {
                    Decision::Yes
                } else {
                    Decision::No(None)
                };
                let _ = approval.reply.send(decision);
                return Ok(());
            }
            Some("answer")
                if self
                    .question
                    .as_ref()
                    .is_some_and(|(id, _)| action["id"].as_u64() == Some(*id)) =>
            {
                let (_, question) = self.question.take().expect("pending question");
                let _ = question
                    .reply
                    .send((!value.trim().is_empty()).then(|| value.to_owned()));
                return Ok(());
            }
            // Also mid-turn, so it can be turned off at once.
            Some("full") => {
                self.conv.ctl.set_full(match value {
                    "on" => true,
                    "off" => false,
                    _ => return Err("Unknown access.".into()),
                });
                return Ok(());
            }
            _ if self.busy => return Err("A turn is already running.".into()),
            _ => {}
        }
        match action["action"].as_str() {
            Some("send" | "continue") => {
                if action["action"] == "continue" {
                    if self.conv.meta.unfinished.is_none() {
                        return Err("There is no interrupted turn to continue.".into());
                    }
                    self.conv.go_on(tx.clone())?;
                } else {
                    let value = value.trim();
                    if value.is_empty() {
                        return Err("Enter a message first.".into());
                    }
                    if let Some(answer) = self.command(value) {
                        self.status = answer?;
                        return Ok(());
                    }
                    *lock(&self.conv.ctl.original_text) = Some(value.to_owned());
                    self.conv.start_turn(value, tx.clone(), true)?;
                }
                self.busy = true;
                self.clear_partial();
                self.activity.clear();
                self.status.clear();
            }
            Some("new" | "load") => {
                let mut next = Conversation::new(
                    self.conv.cfg.clone(),
                    self.conv.rt.clone(),
                    self.conv.ctl.mode(),
                );
                next.ctl.host_ui = self.conv.ctl.host_ui;
                next.ctl.set_full(self.conv.ctl.full_on());
                let warning = if action["action"] == "load" {
                    next.load(value)?
                } else {
                    None
                };
                self.conv = next;
                self.clear_partial();
                self.activity.clear();
                self.status = warning.unwrap_or_default();
            }
            Some("mode") => self
                .conv
                .ctl
                .set_mode(Mode::parse(value).ok_or("Unknown mode.")?),
            Some("effort") => {
                self.conv.cfg.reasoning_effort =
                    crate::config::effort(if value.is_empty() { "off" } else { value })
                        .ok_or("Unknown effort.")?;
            }
            _ => return Err("That action is no longer available.".into()),
        }
        Ok(())
    }

    /// The terminal's commands that work here too. The others are its own, and
    /// shouldn't cost a turn. None: it's a message.
    fn command(&self, text: &str) -> Option<Result<String, String>> {
        let (word, args) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        if !word.starts_with('/') {
            return None;
        }
        if crate::ui::is_command(word) {
            return Some(match word {
                "/jobs" => crate::jobs::command(&self.conv.rt.paths, args, "/jobs").map(|s| crate::plain(&s)).map_err(|e| crate::plain(&e)),
                "/cost" => Ok(crate::plain(&self.conv.cost_report())),
                _ => Err(format!("{word} works in the terminal. Here you can use /jobs, /cost, and the buttons and menus.")),
            });
        }
        let meant = crate::ui::mistyped(text).filter(|_| !crate::commands::exists(&self.conv.rt, text))?;
        Some(Err(format!("No command {word}. Did you mean {meant}?")))
    }

    fn clear_partial(&mut self) {
        self.partial.clear();
        self.partial_from = 0;
    }

    /// What it said before a tool, or before it was asked to go on, is a paragraph of its own.
    fn end_paragraph(&mut self) {
        if !self.partial.is_empty() && !self.partial.ends_with("\n\n") {
            self.partial.push_str("\n\n");
        }
        self.partial_from = self.partial.len();
    }

    fn event(&mut self, event: Ev) {
        match event {
            Ev::Delta(text) => self.partial.push_str(&text),
            Ev::Retract => self.partial.truncate(self.partial_from),
            Ev::GoingOn { .. } => self.end_paragraph(),
            Ev::ToolStart {
                id, verb, detail, ..
            } => {
                self.end_paragraph();
                if self.activity.len() >= 64 {
                    self.activity.remove(0);
                }
                self.activity
                    .push(json!({"id":id,"title":verb,"detail":detail,"summary":"Running…"}));
            }
            Ev::ToolEnd {
                id,
                ok,
                summary,
                diff,
                ..
            } => {
                if let Some(tool) = self.activity.iter_mut().find(|tool| tool["id"] == id) {
                    tool["summary"] = json!(summary);
                    tool["ok"] = json!(ok);
                    tool["diff"] = json!(diff_rows(&diff));
                }
            }
            Ev::Warn(status) | Ev::Info(status) | Ev::Checked { report: status, .. } => {
                self.status = status
            }
            Ev::Ask(approval) => {
                self.interaction_id += 1;
                self.approval = Some((self.interaction_id, approval));
            }
            Ev::Question(question) => {
                self.interaction_id += 1;
                self.question = Some((self.interaction_id, question));
            }
            Ev::File(file) => {
                let _ = file
                    .reply
                    .send(Err("File delivery is unavailable in the browser.".into()));
            }
            Ev::Done {
                msgs,
                summary,
                error,
                used,
                ..
            } => {
                let saved = self
                    .conv
                    .finish_status(msgs, summary, &used, error.is_none());
                self.status = error
                    .map(|e| if e == "cancelled" { "Stopped. Send a message to continue or change direction.".into() } else { e })
                    .or_else(|| saved.err())
                    .unwrap_or_else(|| std::mem::take(&mut self.status));
                self.clear_partial();
                self.approval = None;
                self.question = None;
                self.busy = false;
            }
            _ => {}
        }
    }

    fn snapshot(&self) -> Value {
        let artifacts = self
            .result_dir()
            .ok()
            .and_then(|(dir, path)| std::fs::read_dir(crate::os::anchor(&dir, &path)).ok());
        let mut artifacts: Vec<_> = artifacts
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                (artifact_name(&name) && entry.file_type().ok()?.is_file()).then_some(name)
            })
            .take(32)
            .collect();
        artifacts.sort();
        let before = self.rendered.take();
        let mut rendered = std::collections::HashMap::new();
        let mut html = |text: &str| {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let mut h = DefaultHasher::new();
            text.hash(&mut h);
            let html = rendered.entry(h.finish()).or_insert_with_key(|k| before.get(k).cloned().unwrap_or_else(|| json!(markdown::render(text))));
            html.clone()
        };
        let messages: Vec<_> = self
            .conv
            .msgs
            .iter()
            .filter_map(|m| {
                let role = m["role"].as_str()?;
                let text = m["content"].as_str()?;
                let text = match role {
                    "user" => crate::ui::strip_reminders(text),
                    "assistant" => text.to_owned(),
                    _ => return None,
                };
                if text.trim().is_empty() {
                    return None;
                }
                let mut message = json!({"role":role,"text":text});
                if role == "assistant" {
                    message["html"] = html(&text);
                }
                Some(message)
            })
            .collect();
        *self.rendered.borrow_mut() = rendered;
        let sessions: Vec<_> = crate::session::list(&self.conv.rt.paths)
            .into_iter()
            .map(|s| json!({"id":s.id,"title":s.title}))
            .collect();
        let approval = self.approval.as_ref().map(|(id, a)| {
            json!({
                "session":a.always.as_ref().filter(|_| a.title == crate::tools::ADMIN),"id":id,"title":a.title,"body":a.body,"reason":a.reason,"diff":diff_rows(&a.diff),
            })
        });
        let question = self
            .question
            .as_ref()
            .map(|(id, q)| json!({"id":id,"text":q.question,"options":q.options}));
        json!({
            "server_id":self.server_id, "release_id":self.release_id, "version":env!("CARGO_PKG_VERSION"),
            "workspace": self.conv.rt.paths.root.file_name().unwrap_or_default().to_string_lossy(),
            "model":self.conv.cfg.model, "effort":self.conv.cfg.reasoning_effort, "id":self.conv.meta.id, "title":self.conv.meta.title,
            "mode":self.conv.ctl.mode().label(), "admin":self.conv.ctl.admin(), "full":self.conv.ctl.full_on(), "busy":self.busy, "partial":self.partial, "status":self.status,
            "unfinished":self.conv.meta.unfinished.is_some(), "messages":messages, "sessions":sessions,
            "activity":self.activity, "artifacts":artifacts, "approval":approval, "question":question,
        })
    }

    fn result_dir(&self) -> io::Result<(File, PathBuf)> {
        let id = &self.conv.meta.id;
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(io::Error::other("Invalid session ID"));
        }
        let open = |p: &Path| {
            OpenOptions::new()
                .read(true)
                .custom_flags(crate::os::O_DIRECTORY | crate::os::O_NOFOLLOW)
                .open(p)
        };
        let mut path = self.conv.rt.paths.state.clone();
        let mut dir = open(&path)?;
        for component in ["scratch", "results", id] {
            dir = open(&crate::os::anchor(&dir, &path).join(component))?;
            path.push(component);
        }
        Ok((dir, path))
    }

    fn preview(&self, name: &str) -> Result<Value, String> {
        let mut bytes = self.read_artifact(name, PREVIEW_BYTES)?;
        let truncated = bytes.len() as u64 > PREVIEW_BYTES;
        bytes.truncate(PREVIEW_BYTES as usize);
        Ok(
            json!({"body":String::from_utf8_lossy(&bytes), "truncated":truncated, "session":self.conv.meta.id}),
        )
    }

    fn download(&self, session: &str, name: &str) -> Result<Vec<u8>, String> {
        if session != self.conv.meta.id {
            return Err("Open this artifact in its session to download it.".into());
        }
        let bytes = self.read_artifact(name, DOWNLOAD_BYTES)?;
        if bytes.len() as u64 > DOWNLOAD_BYTES {
            return Err("This artifact is too large to download from the browser.".into());
        }
        Ok(bytes)
    }

    fn read_artifact(&self, name: &str, limit: u64) -> Result<Vec<u8>, String> {
        use crate::os::MetadataExt;
        let unavailable = "This artifact is no longer available.";
        if !artifact_name(name) {
            return Err(unavailable.into());
        }
        let (dir, path) = self.result_dir().map_err(|_| unavailable)?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(crate::os::O_NOFOLLOW | crate::os::O_NONBLOCK)
            .open(crate::os::anchor(&dir, &path).join(name))
            .map_err(|_| unavailable)?;
        let meta = file.metadata().map_err(|_| unavailable)?;
        if !meta.is_file() || meta.nlink() != 1 {
            return Err(unavailable.into());
        }
        let mut bytes = Vec::new();
        file.take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| unavailable)?;
        Ok(bytes)
    }
}

/// Compares in the same time whatever matches, so the key can't be guessed byte by byte.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The addresses to print for a listener: its own, or each one this computer has.
fn addresses(addr: SocketAddr) -> Vec<IpAddr> {
    if !addr.ip().is_unspecified() {
        return vec![addr.ip()];
    }
    #[cfg(windows)]
    {
        // The address of the default route; connecting a UDP socket sends nothing.
        let ours = std::net::UdpSocket::bind((addr.ip(), 0)).and_then(|s| {
            s.connect(if addr.is_ipv6() { "[2001:db8::1]:9" } else { "192.0.2.1:9" })?;
            s.local_addr()
        });
        ours.map(|a| vec![a.ip()]).unwrap_or_default()
    }
    #[cfg(unix)]
    {
    let mut found = Vec::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `list`, each entry is read before freeifaddrs releases them all.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return found;
        }
        let mut entry = list;
        while let Some(ifa) = entry.as_ref() {
            entry = ifa.ifa_next;
            let Some(sa) = ifa.ifa_addr.as_ref() else { continue };
            // Container and VM bridges are only reachable from this computer.
            let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy();
            if ["docker", "br-", "veth", "virbr", "cni", "podman"].iter().any(|p| name.starts_with(p)) {
                continue;
            }
            let ip = match i32::from(sa.sa_family) {
                libc::AF_INET => {
                    let v4 = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    IpAddr::V4(Ipv4Addr::from(u32::from_be(v4.sin_addr.s_addr)))
                }
                libc::AF_INET6 if addr.is_ipv6() => {
                    let v6 = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                    IpAddr::V6(Ipv6Addr::from(v6.sin6_addr.s6_addr))
                }
                _ => continue,
            };
            let link_local = matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local());
            if !ip.is_loopback() && !link_local && !found.contains(&ip) {
                found.push(ip);
            }
        }
        libc::freeifaddrs(list);
    }
    found
    }
}

fn artifact_name(name: &str) -> bool {
    name.strip_suffix(".txt").is_some_and(|stem| {
        !stem.is_empty()
            && stem.len() <= 64
            && stem
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f' | b'-'))
    })
}

fn diff_rows(diff: &[DiffLine]) -> Vec<Value> {
    diff.iter()
        .map(|line| match line {
            DiffLine::Ctx { old, new, text } => {
                json!({"kind":"context", "old":old, "new":new, "text":text})
            }
            DiffLine::Add { new, text } => json!({"kind":"add", "new":new, "text":text}),
            DiffLine::Del { old, text } => json!({"kind":"delete", "old":old, "text":text}),
            DiffLine::Gap(text) => json!({"kind":"gap", "text":text}),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    /// What a reader without sight, or not looking at the tab, relies on.
    #[test]
    fn the_page_can_be_read_and_followed() {
        let page = include_str!("web_ui/index.html");
        let app = include_str!("web_ui/app.js");
        // The faint grey is 1.6:1 against the background; status lines need 4.5:1.
        assert!(!page.contains("text-dim"), "status text in the faint grey");
        assert!(page.contains(r#"<p id="announce" class="sr-only" aria-live="polite">"#), "no live region");
        assert!(app.contains(r#"announce(`Agent: "#) && app.contains("announce(next.approval ?"), "replies and requests aren't read out");
        assert!(page.contains(r#"<div id="interaction" tabindex="-1""#) && app.contains(r#"$("interaction").focus()"#), "a request doesn't take focus");
        assert!(app.contains(r#""Approval needed · ezharness""#), "the tab doesn't say a request waits");
    }

    fn app(tag: &str) -> (super::App, std::path::PathBuf) {
        let (rt, _, base) = crate::tools::tests::test_rt(tag);
        (super::App::new(crate::config::AiConfig::default(), std::sync::Arc::new(rt), crate::config::Mode::Auto, "s".into()), base)
    }

    #[test]
    fn session_grant_requires_the_current_admin_prompt() {
        use serde_json::json;
        use crate::llm::{Approval, Decision, Ev};
        let (mut app,base) = app("web-admin");
        let (tx,_rx) = std::sync::mpsc::channel();
        for offered in [false,true] {
            let (reply,rx) = std::sync::mpsc::channel();
            app.event(Ev::Ask(Approval { title: crate::tools::ADMIN.into(), body: String::new(), reason: String::new(), diff: vec![], always: offered.then(|| "session".into()), turn: None, reply }));
            let id = app.snapshot()["approval"]["id"].clone();
            let _ = app.action(&json!({"action":"approve_session","id":999}),&tx);
            assert!(rx.try_recv().is_err());
            app.action(&json!({"action":"approve_session","id":id}),&tx).unwrap();
            assert_eq!(rx.try_recv().unwrap(), if offered {Decision::Always} else {Decision::No(None)});
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_retry_takes_back_only_the_reply_that_broke_off() {
        use crate::llm::Ev;
        let (mut app, base) = app("web-retract");
        app.event(Ev::Delta("Let me look.".into()));
        app.event(Ev::ToolStart { id: "1".into(), verb: "Read".into(), detail: "a".into(), depth: 0 });
        app.event(Ev::Delta("Now I k".into()));
        app.event(Ev::Retract);
        app.event(Ev::Delta("Now I know.".into()));
        assert_eq!(app.snapshot()["partial"], "Let me look.\n\nNow I know.");
        app.event(Ev::GoingOn { answer: "Now I know.".into() });
        app.event(Ev::Delta("Still so.".into()));
        assert_eq!(app.snapshot()["partial"], "Let me look.\n\nNow I know.\n\nStill so.");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn polling_a_long_conversation_is_cheap() {
        use serde_json::json;
        let (mut app, base) = app("web-poll");
        let text = "Some **bold** text with `code` and a [link](https://example.com).\n\n- one\n- two\n\n".repeat(25);
        app.conv.msgs = (0..400).map(|i| json!({"role": if i % 2 == 0 { "user" } else { "assistant" }, "content": text})).collect();
        let first = app.snapshot();
        let start = std::time::Instant::now();
        for _ in 0..20 {
            assert_eq!(app.snapshot()["messages"], first["messages"]);
        }
        eprintln!("20 polls took {:?}", start.elapsed());
        // What's shown is what's there: also after a change.
        app.conv.msgs[1]["content"] = json!("changed");
        assert_eq!(app.snapshot()["messages"][1]["text"], "changed");
        app.conv.msgs.push(json!({"role": "user", "content": "more"}));
        assert_eq!(app.snapshot()["messages"].as_array().unwrap().len(), 401);
        let _ = std::fs::remove_dir_all(base);
    }
}
