//! The messaging gateway: `ezharness gateway` serves the agent to a chat
//! network through a connector process (Matrix first, see docs/connectors.md).
//! Each chat is its own conversation and session; turns run one at a time,
//! with the same jail, sandbox and approval rules as the terminal.
mod connector;
pub mod proto;
mod progress;
mod render;
mod scheduled;
mod speech;
mod told;
mod voice;

use crate::os::Real;
use crate::config::{AiConfig, Mode};
use crate::conv::Conversation;
use crate::llm::{Decision, Ev, Outgoing, RunUsage};
use crate::rt::{lock, Runtime};
use crate::session::{self, Todo};
use crate::native_memory as memory;
use self::progress::{Card, Outcome};
use connector::Connector;
use proto::{In, Out, PROTOCOL};
use render::{Answer, Phase, Step, StepState};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

// It only passes through a channel, so the size of its largest variant doesn't matter.
#[allow(clippy::large_enum_variant)]
pub enum Input {
    /// A line from the connector (with the generation of the process that sent it).
    Conn(u64, In),
    ConnExit(u64),
    /// An agent event for a chat.
    Agent(String, Ev),
    JobDone(Result<String, String>),
    /// A host job ended: what to tell the owner (None when it ran silently) and whether it failed.
    HostJobDone(scheduled::HostResult),
    VoiceDone(Result<String, String>),
    SpeechDone(Arc<std::sync::atomic::AtomicBool>, Result<(Vec<u8>, u64), String>),
}

/// Minimum time between edits of the progress message.
const EDIT_EVERY: Duration = Duration::from_secs(3);

/// Where a turn's steps go. The live card always shows the latest ones; with
/// `Thread`, every finished step is also posted, in full, in a thread under
/// the card, so the whole run can be replayed without cluttering the room.
#[derive(Clone, Copy, Debug, PartialEq)]
enum StepsView {
    Card,
    Thread,
}

impl StepsView {
    /// `EZHARNESS_GATEWAY_STEPS`: `card` (default) or `thread`.
    fn from_env() -> Self {
        Self::parse(&std::env::var("EZHARNESS_GATEWAY_STEPS").unwrap_or_default())
    }
    fn parse(v: &str) -> Self {
        match v.trim().to_ascii_lowercase().as_str() {
            "thread" | "threads" => StepsView::Thread,
            "" | "card" => StepsView::Card,
            other => {
                log(format!("EZHARNESS_GATEWAY_STEPS={other} isn't card or thread; using card"));
                StepsView::Card
            }
        }
    }
}

/// Time between progress edits: often at first, then less as a task runs on,
/// so a long task stays inside homeserver rate limits (Synapse's default allows
/// one message per 5 s after a burst of 10).
fn edit_interval(elapsed: Duration) -> Duration {
    (elapsed / 10).clamp(EDIT_EVERY, Duration::from_secs(30))
}
/// With nothing new, the card is still edited this often: its clock moving
/// shows that the turn is alive.
const HEARTBEAT: Duration = Duration::from_secs(60);
/// A task that runs this long says when it finishes an item of its list.
const MILESTONES_AFTER: Duration = Duration::from_secs(600);
const DEFAULT_MAX_LEN: usize = 12_000;
/// How often a task goes on by itself after a restart. It may be what crashes ezharness.
const MAX_RESUMES: u32 = 5;
const CONNECTOR: &str = "ezharness-matrix";

static SIGNALS: AtomicUsize = AtomicUsize::new(0);

extern "C" fn on_signal(_: libc::c_int) {
    if SIGNALS.fetch_add(1, Ordering::SeqCst) >= 1 {
        unsafe { libc::_exit(130) };
    }
}

pub fn run(cfg: AiConfig, rt: Arc<Runtime>, mode: Mode, connector: Option<PathBuf>) -> i32 {
    let allow = parse_allow(&std::env::var("EZHARNESS_GATEWAY_ALLOW").unwrap_or_default());
    if allow.is_empty() {
        eprintln!(
            "ezharness gateway: set EZHARNESS_GATEWAY_ALLOW to the Matrix IDs that may talk to the agent, e.g.\n  EZHARNESS_GATEWAY_ALLOW=@you:example.org\n\
             The agent changes files and runs commands in {}, so nobody else may reach it.",
            rt.paths.root.display()
        );
        return 2;
    }
    let chosen = match choose_connector(connector, &rt) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ezharness gateway: {e}");
            return 2;
        }
    };
    let matrix = chosen.plugin.is_none();
    if let Some(bad) = allow.iter().find(|a| matrix && !valid_user_id(a)) {
        eprintln!("ezharness gateway: `{bad}` in EZHARNESS_GATEWAY_ALLOW is not a full Matrix ID like @you:example.org");
        return 2;
    }
    if matrix && !chosen.state.join("session.json").is_file() {
        eprintln!("ezharness gateway: the Matrix connector isn't logged in yet. Run this once:\n  {} login", chosen.exe.display());
        return 2;
    }
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
    }
    // Its settings, but not the login password (only `login` uses it).
    let prefix = chosen.plugin.as_deref().map(crate::plugins::env_prefix).unwrap_or_else(|| "EZHARNESS_MATRIX_".into());
    let env: Vec<(String, String)> = std::env::vars().filter(|(k, _)| (k.starts_with(&prefix) && k != "EZHARNESS_MATRIX_PASSWORD") || k == "RUST_LOG").collect();
    let (tx, rx) = mpsc::channel();
    let mut scheduler = scheduled::Scheduler::default();
    scheduler.enabled = matrix;
    let voice = voice::Voice::new(matrix, &rt.paths.home);
    let speech = speech::Speech::new(matrix, &rt.paths);
    let told = told::Told::open(&rt.paths);
    let mut gw = Gateway {
        out: Outbox { conn: Connector::new(chosen.exe, chosen.show, chosen.state, env), max_len: DEFAULT_MAX_LEN, waiting_for: HashMap::new(), private: HashMap::new(), owner_only: false },
        sessions: load_sessions(&rt.paths.sessions().join("chats.json")),
        cfg,
        rt,
        mode,
        allow,
        tx,
        network: chosen.plugin.unwrap_or_else(|| "Matrix".into()),
        account: String::new(),
        native_matrix: matrix,
        dropped_private: Default::default(),
        origins: HashMap::new(),
        reaction_approvals: false,
        threads: false,
        files: false,
        steps: StepsView::from_env(),
        chats: HashMap::new(),
        active: None,
        queue: VecDeque::new(),
        scheduler,
        voice,
        speech,
        told,
    };
    gw.banner();
    if let Err(e) = gw.start_connector() {
        eprintln!("ezharness gateway: {e}");
        return 1;
    }
    loop {
        if SIGNALS.load(Ordering::SeqCst) > 0 {
            gw.shutdown(&rx);
            return 0;
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(input) => gw.handle(input),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return 1,
        }
        gw.tick();
    }
}

/// What a connector request was for, so its answer (`sent`) can be used.
enum Purpose {
    /// The progress message. `last` is the final text to apply, and `thread`
    /// the steps to post under it, once its id arrives.
    Progress {
        account: String,
        owner: Option<String>,
        last: Option<(Outcome, String)>,
        thread: Vec<String>,
    },
    /// Forget an on-disk progress card after the final edit is confirmed.
    CardEdit { file: PathBuf },
    /// An approval request: the user can answer with a reaction on it.
    Approval,
    /// A file, and who waits to hear that it arrived.
    File { copy: PathBuf, reply: Sender<Result<(), String>> },
    /// A program's task: the agent starts on it when the owner can see it.
    Told { id: String },
}

/// Sending side: the connector plus bookkeeping, kept apart from the chats
/// so both can be borrowed at once.
struct Outbox {
    conn: Connector,
    max_len: usize,
    waiting_for: HashMap<u64, (String, Purpose)>,
    /// Chats with the verified owner alone, and who that is.
    private: HashMap<String, String>,
    /// The connector makes sure of that for everything it posts there (see `In::Ready`).
    owner_only: bool,
}

impl Outbox {
    /// Post Markdown (split if long). Returns the request id of the last part.
    fn say(&mut self, chat: &str, text: &str, notice: bool) -> u64 {
        let mut req = 0;
        for part in render::split_markdown(text, self.max_len) {
            req = self.conn.next_req();
            self.conn.send(match self.private.get(chat).cloned() {
                Some(owner) if !self.owner_only => Out::PrivateSend { req, chat: chat.into(), owner, text: part },
                owner => Out::Send { req, chat: chat.into(), text: part, notice, thread: None, owner },
            });
        }
        req
    }
    /// It's private, and this connector can only post plain messages like that.
    fn messages_only(&self, chat: &str) -> bool {
        self.private.contains_key(chat) && !self.owner_only
    }
    /// Post a notice in the thread under `root`.
    fn say_in_thread(&mut self, chat: &str, root: &str, text: &str) {
        if self.messages_only(chat) {
            return;
        }
        for part in render::split_markdown(text, self.max_len) {
            let req = self.conn.next_req();
            self.conn.send(Out::Send { req, chat: chat.into(), text: part, notice: true, thread: Some(root.into()), owner: self.private.get(chat).cloned() });
        }
    }
    /// A card is one message so a single event ID identifies it.
    fn card(&mut self, chat: &str, text: &str, owner: Option<String>) -> u64 {
        let req = self.conn.next_req();
        let text = render::split_markdown(text, self.max_len).into_iter().next().unwrap_or_default();
        self.conn.send(Out::Send { req, chat: chat.into(), text, notice: true, thread: None, owner });
        req
    }

    fn edit_as(&mut self, chat: &str, id: &str, text: String, owner: Option<String>) -> u64 {
        let req = self.conn.next_req();
        let text = render::split_markdown(&text, self.max_len).into_iter().next().unwrap_or_default();
        self.conn.send(Out::Edit { req, chat: chat.into(), id: id.into(), text, notice: true, owner });
        req
    }

    /// Post a file. The connector only sees its own folder, so it gets a copy there.
    fn file(&mut self, chat: &str, f: Outgoing) {
        if self.messages_only(chat) {
            let _ = f.reply.send(Err("this chat's connector can't send files privately".into()));
            return;
        }
        if !self.conn.ready {
            let _ = f.reply.send(Err("the connection to the chat is down at the moment".into()));
            return;
        }
        let req = self.conn.next_req();
        let copy = self.conn.state.join(format!("{OUTGOING}{req}"));
        if let Err(e) = write_copy(&copy, &f.data) {
            let _ = f.reply.send(Err(format!("could not copy it for the connector: {e}")));
            return;
        }
        self.conn.send(Out::File { req, chat: chat.into(), path: copy.display().to_string(), name: f.name, mime: f.mime.into(), owner: self.private.get(chat).cloned() });
        self.waiting_for.insert(req, (chat.to_string(), Purpose::File { copy, reply: f.reply }));
    }
    /// Post a voice note, to its owner alone.
    fn voice(&mut self, chat: &str, owner: String, audio: &[u8], duration: u64) {
        let req = self.conn.next_req();
        let copy = self.conn.state.join(format!("{OUTGOING}{req}"));
        if !self.conn.ready {
            return;
        }
        if let Err(e) = write_copy(&copy, audio) {
            log(format!("voice replies: could not copy it for the connector: {e}"));
            return;
        }
        self.conn.send(Out::PrivateVoice { req, chat: chat.into(), owner, path: copy.display().to_string(), duration });
        // Nobody waits for it. If it fails, the log says so.
        self.waiting_for.insert(req, (chat.to_string(), Purpose::File { copy, reply: mpsc::channel().0 }));
    }
    /// The connector is gone, and the files it was sending with it.
    fn drop_files(&mut self) {
        for (_, (_, p)) in self.waiting_for.extract_if(|_, (_, p)| matches!(p, Purpose::File { .. })) {
            if let Purpose::File { copy, reply } = p {
                file_done(&copy, &reply, Err("the connection to the chat broke off. It may have arrived anyway, so ask the user".into()));
            }
        }
    }
    fn react(&mut self, chat: &str, id: &str, key: &str) {
        let req = self.conn.next_req();
        self.conn.send(Out::React { req, chat: chat.into(), id: id.into(), key: key.into() });
    }
    fn typing(&mut self, chat: &str, on: bool) {
        self.conn.send(Out::Typing { chat: chat.into(), on });
    }
}

/// How the copies of files for the connector are called, in its folder.
const OUTGOING: &str = "outgoing-";

/// The connector can write in that folder too. If it left a link there, this
/// doesn't follow it (see `paths::write_atomic`).
fn write_copy(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use crate::os::OpenOptionsExt;
    let _ = std::fs::remove_file(path);
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?.write_all(data)
}

fn file_done(copy: &Path, reply: &Sender<Result<(), String>>, how: Result<(), String>) {
    let _ = std::fs::remove_file(copy);
    let _ = reply.send(how);
}

enum Progress {
    NotSent,
    Sending(u64),
    Sent(Card),
    Failed,
}

/// What the user sees of the turn in progress.
struct TurnView {
    started: Instant,
    steps: Vec<Step>,
    todos: Vec<Todo>,
    /// Reply text of the current model round.
    text: String,
    /// What it reported before it was asked to go on, until it reports again.
    report: Option<String>,
    progress: Progress,
    dirty: bool,
    last_edit: Instant,
    compacting: bool,
    /// Steps already posted in the card's thread (see `StepsView::Thread`).
    threaded: usize,
    /// When the agent last did anything.
    last_active: Instant,
    /// When each running action started, by its id.
    running: HashMap<String, Instant>,
    /// How big the last request was, as the model reported it: the saved
    /// history only grows when the turn ends, so this is the live size.
    prompt: u64,
}

impl TurnView {
    fn new(compacting: bool) -> Self {
        TurnView { started: Instant::now(), steps: vec![], todos: vec![], text: String::new(), report: None, progress: Progress::NotSent, dirty: false, last_edit: Instant::now(), compacting, threaded: 0, last_active: Instant::now(), running: HashMap::new(), prompt: 0 }
    }
    fn render(&self, phase: &Phase) -> String {
        render::activity(&self.steps, &self.todos, self.started.elapsed(), phase)
    }
    fn live(&self, waiting: bool) -> render::Live {
        render::Live { quiet: Some(self.last_active.elapsed()), running: self.running.iter().map(|(id, t)| (id.clone(), t.elapsed())).collect(), waiting }
    }
    fn render_working(&self, waiting: bool) -> String {
        render::activity_live(&self.steps, &self.todos, self.started.elapsed(), &Phase::Working, &self.live(waiting))
    }
}

enum Waiting {
    /// `req` posted it, and `msg` is the message it became.
    Approval { admin: bool, reply: Sender<Decision>, always: bool, turn: bool, req: u64, msg: Option<String> },
    Question { reply: Sender<Option<String>>, options: Vec<String> },
}

struct Chat {
    conv: Conversation,
    view: Option<TurnView>,
    waiting: Option<Waiting>,
    /// Who sent a voice note since the last answer: that is spoken, too.
    spoken_by: Option<String>,
    /// For `!retry`.
    last: Option<Last>,
}

/// The message that the last turn started with, and how that ended.
#[derive(Clone)]
struct Last {
    session: String,
    text: String,
    typed: Option<String>,
    origin: (Option<String>, Option<String>),
    /// A program gave it.
    told: bool,
    spoken: bool,
    spoken_by: Option<String>,
    error: Option<String>,
}

struct Gateway {
    cfg: AiConfig,
    rt: Arc<Runtime>,
    mode: Mode,
    allow: Vec<String>,
    tx: Sender<Input>,
    out: Outbox,
    network: String,
    account: String,
    native_matrix: bool,
    dropped_private: std::collections::HashSet<String>,
    /// Who wrote which message, and what. The last one: was it a voice note?
    origins: HashMap<String, (String,String,String,bool)>,
    /// The connector's reactions can approve (see `In::Ready`).
    reaction_approvals: bool,
    /// The connector can post in threads (see `In::Ready`).
    threads: bool,
    /// The connector can post files (see `In::Ready`).
    files: bool,
    /// Where the steps of a turn go (`EZHARNESS_GATEWAY_STEPS`).
    steps: StepsView,
    chats: HashMap<String, Chat>,
    /// The chat whose turn (or compaction) is running. One at a time.
    active: Option<String>,
    /// Messages waiting for another chat's turn: (chat, text, message id).
    queue: VecDeque<(String, String, String)>,
    /// chat → session id, so a room continues its conversation after a restart.
    sessions: HashMap<String, String>,
    scheduler: scheduled::Scheduler,
    voice: voice::Voice,
    speech: speech::Speech,
    told: told::Told,
}

impl Gateway {
    fn banner(&self) {
        let rt = &self.rt;
        log(format!("ezharness {} gateway · {} · workspace {}", env!("CARGO_PKG_VERSION"), rt.soul().name, rt.paths.root.display()));
        let steps = if self.steps == StepsView::Thread { "card + thread" } else { "card" };
        log(format!("model {} · mode {} · sandbox {} · steps {steps}", self.cfg.model, self.mode.label(), rt.sandbox.backend.label()));
        log(format!("allowed: {}", self.allow.join(", ")));
        let plugins = rt.plugins.current();
        if !plugins.is_empty() {
            log(format!("plugins: {}", plugins.iter().map(|p| p.label()).collect::<Vec<_>>().join(", ")));
        }
        for n in &rt.notices {
            log(format!("warning: {n}"));
        }
        if !rt.sandbox.active() {
            log("no OS sandbox here: every command that isn't read-only asks for approval in chat".into());
        }
        if rt.sandbox.backend != crate::sandbox::Backend::Bwrap {
            log(format!("warning: bubblewrap isn't available, so commands use any site without asking, plugin tools don't work, and the connector runs without isolation. {}", rt.sandbox.note));
        }
    }

    fn start_connector(&mut self) -> Result<(), String> {
        let voice_requested = self.cfg.run_commands && self.voice.enabled();
        let voice = voice_requested
            && self.out.conn.state.real().is_ok_and(|p| !p.starts_with(&self.rt.paths.root));
        if voice_requested && !voice {
            log("voice notes need connector state outside the workspace".into());
        }
        let hello = Out::Hello { protocol: PROTOCOL, allow: self.allow.clone(), name: self.rt.soul().name, voice };
        // What an earlier one didn't get to send.
        for f in std::fs::read_dir(&self.out.conn.state).into_iter().flatten().flatten() {
            if f.file_name().to_string_lossy().starts_with(OUTGOING) {
                let _ = std::fs::remove_file(f.path());
            }
        }
        self.voice.clear_inbox(&self.out.conn.state);
        self.out.conn.start(&self.rt, &hello, &self.tx)?;
        log(format!("started {}", self.out.conn.exe.display()));
        Ok(())
    }

    fn handle(&mut self, input: Input) {
        match input {
            Input::Conn(generation, msg) if generation == self.out.conn.generation => self.on_connector(msg),
            Input::ConnExit(generation) if generation == self.out.conn.generation => {
                let delay = self.out.conn.on_exit();
                self.out.drop_files();
                self.told_disconnected();
                self.progress_disconnected();
                self.scheduler.disconnected();
                self.voice.cancel(None);
                self.speech.cancel(None);
                self.complete_delivery(None, false);
                log(format!("the connector stopped; restarting it in {}s", delay.as_secs()));
            }
            Input::Conn(..) | Input::ConnExit(_) => {}
            Input::Agent(chat, ev) => self.on_agent(&chat, ev),
            Input::JobDone(outcome) => self.finish_job(outcome),
            Input::HostJobDone(result) => self.finish_host_job(result),
            Input::VoiceDone(transcript) => self.finish_voice(transcript),
            Input::SpeechDone(which, result) => self.finish_speech(which, result),
        }
    }

    fn tick(&mut self) {
        if self.out.conn.restart_due()
            && let Err(e) = self.start_connector()
        {
            log(e);
            self.out.conn.on_exit();
        }
        self.tick_reminders();
        self.tick_jobs();
        self.tick_told();
        for kept in [&self.speech.kept, &self.voice.kept] {
            if speech::let_go_if_idle(kept, speech::IDLE) {
                log("stopped an idle voice app: it starts again when it's needed".into());
            }
        }
        let Some(chat) = self.active.clone() else { return };
        if !self.out.conn.ready || self.out.messages_only(&chat) {
            return;
        }
        let Some(c) = self.chats.get_mut(&chat) else { return };
        let waiting = c.waiting.is_some();
        let Some(v) = c.view.as_mut() else { return };
        if v.compacting || !v.steps.iter().any(|s| matches!(s, Step::Tool { .. })) {
            return;
        }
        match &v.progress {
            Progress::NotSent => {
                let owner = self.out.private.get(&chat).cloned();
                let req = self.out.card(&chat, &v.render_working(waiting), owner.clone());
                self.out.waiting_for.insert(req, (chat.clone(), Purpose::Progress { account: self.account.clone(), owner, last: None, thread: vec![] }));
                v.progress = Progress::Sending(req);
                v.dirty = false;
                v.last_edit = Instant::now();
            }
            Progress::Sent(card) if card.account == self.account && card.owner.as_ref() == self.out.private.get(&chat)
                && ((v.dirty && v.last_edit.elapsed() >= edit_interval(v.started.elapsed())) || v.last_edit.elapsed() >= HEARTBEAT) => {
                self.out.edit_as(&chat, &card.id, v.render_working(waiting), card.owner.clone());
                v.dirty = false;
                v.last_edit = Instant::now();
            }
            _ => {}
        }
        if self.steps == StepsView::Thread && self.threads
            && let Progress::Sent(card) = &v.progress
            && card.account == self.account && card.owner.as_ref() == self.out.private.get(&chat)
        {
            let (msgs, next) = render::step_messages(&v.steps, v.threaded, false);
            v.threaded = next;
            let id = card.id.clone();
            for m in msgs {
                self.out.say_in_thread(&chat, &id, &m);
            }
        }
    }

    // ───────────────────────────── from the connector ─────────────────────────────

    fn on_connector(&mut self, msg: In) {
        match msg {
            In::Ready { protocol, account, network, max_len, reaction_approvals, threads, files, jobs, voice, owner_only } => {
                self.out.owner_only = owner_only;
                if protocol != PROTOCOL {
                    log(format!("the connector speaks protocol {protocol}, this gateway {PROTOCOL}; trying anyway"));
                }
                if !network.trim().is_empty() {
                    self.network = network;
                }
                self.out.max_len = max_len.unwrap_or(DEFAULT_MAX_LEN).clamp(500, 60_000);
                self.reaction_approvals = reaction_approvals;
                self.threads = threads;
                self.files = files;
                self.speech.able = voice;
                self.warm_speaker();
                if self.steps == StepsView::Thread && !threads {
                    log("this connector can't post in threads; showing steps on the card only".into());
                }
                self.account = account.clone();
                log(format!("connected to {} as {account}", self.network));
                self.out.conn.on_ready();
                self.scheduler.ready(jobs, &account);
                self.recover_cards();
                let told = self.tell_cut_off();
                // Only if it said that it was going: one that keeps crashing stays quiet.
                if std::fs::remove_file(self.restarting()).is_ok() {
                    for chat in self.known_chats().iter().filter(|c| !told.contains(c)) {
                        self.out.say(chat, "✅ I'm back. You can continue.", false);
                    }
                }
            }
            In::Message { chat, from, id, text, files, private, voice, verified_dm } => {
                if !self.allow.contains(&from) {
                    log(format!("ignored a message from {from}: not in EZHARNESS_GATEWAY_ALLOW"));
                    return;
                }
                let owner = self.native_matrix && verified_dm
                    && memory::matrix_owner(&self.rt.paths, &self.account).as_deref() == Some(from.as_str());
                if !self.set_private(&chat,&from,owner) {
                    log(format!("{chat}: who can read it changed while I was working. Ignored a message"));
                    return;
                }
                self.scheduler.heard(&chat, &from, private);
                if self.origins.len() >= 256 { self.origins.clear(); }
                self.origins.insert(id.clone(),(from.clone(),id.clone(),text.clone(),voice));
                self.out.conn.send(Out::Read { chat: chat.clone(), id: id.clone() });
                if voice {
                    self.start_voice(chat, from, id, files, private);
                } else {
                    self.on_message(chat, from, id.clone(), text, files, private);
                    if !self.queue.iter().any(|(_,_,queued)|queued==&id) { self.origins.remove(&id); }
                }
            }
            In::Reaction { chat, from, id, key, trusted } => self.on_reaction(&chat, &from, &id, &key, trusted),
            In::Joined { chat, by } => {
                log(format!("joined {chat} (invited by {by})"));
                let host = std::fs::read_to_string("/etc/hostname").map(|h| h.trim().to_string()).unwrap_or_default();
                let greeting = format!(
                    "👋 Hi, I'm **{}**. I work in {}{}, with the same rules as in the terminal (mode **{}**). Send me a task, or `!help` for commands.",
                    render::escape(&self.rt.soul().name),
                    render::code(&self.rt.paths.root.display().to_string()),
                    if host.is_empty() { String::new() } else { format!(" on {}", render::escape(&host)) },
                    self.mode.label().to_uppercase()
                );
                self.out.say(&chat, &greeting, true);
            }
            In::Sent { req, id } => self.on_sent(req, id),
            In::Error { req, message } => {
                log(format!("connector error: {message}"));
                if let Some(req) = req {
                    self.complete_delivery(Some(req), false);
                    self.reminded(req, false);
                }
                match req.and_then(|r| self.out.waiting_for.remove(&r)) {
                    Some((chat, Purpose::Progress { .. })) => {
                        if let Some(v) = self.chats.get_mut(&chat).and_then(|c| c.view.as_mut())
                            && matches!(v.progress, Progress::Sending(r) if Some(r) == req)
                        {
                            v.progress = Progress::Failed;
                        }
                    }
                    Some((_, Purpose::File { copy, reply })) => file_done(&copy, &reply, Err(message)),
                    Some((_, Purpose::Told { id })) => self.told_failed(&id, format!("it couldn't be posted in the owner's chat, so the agent didn't get it: {message}")),
                    _ => {}
                }
            }
            In::Log { level, message } => log(format!("{} {level}: {message}", self.network.to_lowercase())),
            In::Unknown => {}
        }
    }

    fn on_sent(&mut self, req: u64, id: String) {
        self.complete_delivery(Some(req), true);
        self.reminded(req, true);
        let Some((chat, purpose)) = self.out.waiting_for.remove(&req) else { return };
        match purpose {
            Purpose::Progress { account, owner, last, thread } => {
                let card = Card { account, chat: chat.clone(), owner, id };
                if let Some((outcome, text)) = last {
                    if card.account == self.account && card.owner.as_ref() == self.out.private.get(&chat) {
                        for m in thread {
                            self.out.say_in_thread(&chat, &card.id, &m);
                        }
                    }
                    self.finish_card(&card, outcome, text);
                } else {
                    self.remember_card(&card);
                    if let Some(v) = self.chats.get_mut(&chat).and_then(|c| c.view.as_mut())
                        && matches!(v.progress, Progress::Sending(r) if r == req)
                    {
                        v.progress = Progress::Sent(card);
                    }
                }
            }
            Purpose::CardEdit { file } => {
                if let Err(e) = std::fs::remove_file(file)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    log(format!("could not clear progress card: {e}"));
                }
            }
            Purpose::File { copy, reply } => file_done(&copy, &reply, Ok(())),
            Purpose::Told { id } => self.told_shown(&id),
            Purpose::Approval => {
                // Not an earlier one's, answered before this came: a tap there isn't about this one.
                if let Some(Waiting::Approval { msg, req: posted, .. }) = self.chats.get_mut(&chat).and_then(|c| c.waiting.as_mut())
                    && msg.is_none() && *posted == req
                {
                    *msg = Some(id.clone());
                    // One-tap answers, when a tap can be trusted to approve.
                    if self.reaction_approvals {
                        self.out.react(&chat, &id, "✅");
                        self.out.react(&chat, &id, "❌");
                    }
                }
            }
        }
    }

    fn on_message(&mut self, chat: String, from: String, id: String, text: String, files: Vec<proto::File>, private: bool) {
        if files.is_empty() && let Some((name, args)) = render::parse_command(&text) && name == "jobs" {
            self.job_command(&chat, &from, private, &args);
            return;
        }
        let mut text = text.trim().to_string();
        for note in self.take_files(&files) {
            text.push_str(if text.is_empty() { "" } else { "\n\n" });
            text.push_str(&note);
        }
        if text.is_empty() {
            return;
        }
        self.ensure_chat(&chat);
        if let Some((name, args)) = render::parse_command(&text) {
            self.command(&chat, &name, &args);
            return;
        }
        if self.chats.get(&chat).is_some_and(|c| c.waiting.is_some()) {
            self.answer(&chat, &text, Some(&id));
            self.card_below(&chat);
            return;
        }
        let mut text = crate::commands::expand(&self.rt, &text, &['!', '/']).unwrap_or(text);
        if self.speech.wanted(&chat, false) {
            self.chats.get_mut(&chat).expect("chat").spoken_by = Some(from);
            text += &format!("\n\n<system-reminder>{}</system-reminder>", speech::ALOUD);
        }
        self.dispatch_prompt(chat, id, text);
    }

    fn dispatch_prompt(&mut self, chat: String, id: String, text: String) {
        if self.active.as_deref() == Some(chat.as_str()) {
            let c = self.chats.get_mut(&chat).expect("chat");
            if c.view.as_ref().is_some_and(|v| !v.compacting) {
                let (actor, typed, spoken) = self.origins.remove(&id).map_or((None, None, false), |(from, _, typed, spoken)| (Some(from), Some(typed), spoken));
                let typed = typed.filter(|t| !t.trim().is_empty());
                lock(&c.conv.ctl.inbox).push(crate::rt::Said { text, typed, spoken, actor, id: Some(id.clone()) });
                self.out.react(&chat, &id, "👀");
                self.card_below(&chat);
                return;
            }
        }
        // A scheduled job runs alongside: only another chat's turn waits.
        if self.active.is_some() {
            self.queue.push_back((chat.clone(), text, id.clone()));
            self.out.react(&chat, &id, "⏳");
            return;
        }
        self.apply_origin(&chat, &id);
        self.start_turn(&chat, text);
    }

    /// The user wrote during the turn: the card moves below their message, so
    /// the latest thing in the chat shows that the agent is at work.
    fn card_below(&mut self, chat: &str) {
        let Some(v) = self.chats.get_mut(chat).and_then(|c| c.view.as_mut()) else { return };
        if !matches!(&v.progress, Progress::Sent(card) if card.account == self.account && card.owner.as_ref() == self.out.private.get(chat)) {
            return;
        }
        let Progress::Sent(card) = std::mem::replace(&mut v.progress, Progress::NotSent) else { return };
        let text = v.render(&Phase::Moved);
        self.finish_card(&card, Outcome::Moved, text);
    }

    fn apply_origin(&mut self, chat: &str, id: &str) {
        if let Some((from,id,text,spoken)) = self.origins.remove(id) && let Some(c) = self.chats.get(chat) {
            *lock(&c.conv.ctl.origin) = (Some(from),Some(id));
            // A file alone has no text: then it's the note about that file.
            *lock(&c.conv.ctl.original_text) = Some(text).filter(|t| !t.trim().is_empty());
            c.conv.ctl.spoken.store(spoken, Ordering::Relaxed);
        }
    }

    fn on_reaction(&mut self, chat: &str, from: &str, id: &str, key: &str, trusted: bool) {
        if !self.allow.iter().any(|a| a == from) {
            return;
        }
        let on_approval = matches!(self.chats.get(chat).and_then(|c| c.waiting.as_ref()), Some(Waiting::Approval { msg: Some(m), .. }) if m == id);
        match (on_approval, render::reaction_answer(key)) {
            // Declining is always safe; approving needs an authenticated reaction.
            (true, Some(false)) => self.answer(chat, "n", None),
            (true, Some(true)) if trusted => self.answer(chat, "y", None),
            (true, Some(true)) => {
                let why = if self.network == "Matrix" { "Matrix apps don't encrypt reactions, so I can't tell it came from your verified session" } else { "I can't tell for sure that it came from you" };
                self.out.say(chat, &format!("🔒 A reaction can't approve this: {why}. Reply **y** to allow it."), true);
            }
            _ => {}
        }
    }

    /// Move files the connector downloaded into the scratchpad and
    /// describe them for the agent.
    fn take_files(&self, files: &[proto::File]) -> Vec<String> {
        let inbox = self.out.conn.state.join("inbox");
        let dest_dir = self.rt.paths.scratch().join("inbox");
        // A command can leave a link there, which could lead anywhere.
        if std::fs::symlink_metadata(&dest_dir).is_ok_and(|m| !m.is_dir()) {
            let _ = std::fs::remove_file(&dest_dir);
        }
        let lost = |name: &str| format!("[The user sent a file, {name}, but it couldn't be saved here. Tell them.]");
        let mut notes = vec![];
        for f in files {
            let src = Path::new(&f.path);
            // Only files from the connector's own inbox: never let it make us copy anything else.
            let inside = match (src.real(), inbox.real()) {
                (Ok(s), Ok(i)) => s.starts_with(i) && s.is_file(),
                _ => false,
            };
            let name = safe_file_name(if f.name.is_empty() { src.file_name().and_then(|n| n.to_str()).unwrap_or("file") } else { &f.name });
            if !inside {
                log(format!("ignored a file outside the connector's inbox: {}", f.path));
                notes.push(lost(&name));
                continue;
            }
            let _ = std::fs::create_dir_all(&dest_dir);
            // Phones call many photos the same.
            let dest = (1..).map(|n| dest_dir.join(if n == 1 { name.clone() } else { format!("{n}-{name}") })).find(|p| std::fs::symlink_metadata(p).is_err()).expect("a free name");
            let moved = std::fs::rename(src, &dest).is_ok() || (std::fs::copy(src, &dest).is_ok() && std::fs::remove_file(src).is_ok());
            if !moved {
                log(format!("could not move {} into the scratchpad", f.path));
                notes.push(lost(&name));
                continue;
            }
            let size = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
            let rel = self.rt.jail.rel(&dest);
            notes.push(crate::pictures::note(&rel, &f.mime, &human_size(size)));
        }
        notes
    }

    fn route(&self, chat: &str) -> String {
        match self.out.private.get(chat) {
            Some(owner) => format!("dm:{}/{owner}/{chat}", self.account),
            None => chat.into(),
        }
    }

    fn set_private(&mut self, chat: &str, from: &str, verified_owner: bool) -> bool {
        let current = self.out.private.get(chat).map(String::as_str);
        if current == verified_owner.then_some(from) { return !self.dropped_private.contains(chat); }
        if self.active.as_deref() == Some(chat) {
            if current.is_some() && let Some(c) = self.chats.get_mut(chat) {
                self.dropped_private.insert(chat.into());
                c.conv.ctl.revoke_admin();
                c.waiting = None;
                lock(&c.conv.ctl.inbox).clear();
                c.conv.ctl.cancel.store(true, Ordering::SeqCst);
            }
            return false;
        }
        self.chats.remove(chat);
        self.queue.retain(|(room,..)| room != chat);
        if verified_owner {
            self.out.private.insert(chat.into(),from.into());
        } else {
            self.out.private.remove(chat);
        }
        true
    }

    fn ensure_chat(&mut self, chat: &str) {
        if self.chats.contains_key(chat) {
            return;
        }
        let route = self.route(chat);
        let private = self.out.private.contains_key(chat);
        let cfg = AiConfig { channel: Some(self.network.clone()), sends_files: self.files && !self.out.messages_only(chat), reminds: self.scheduler.on(), ..self.cfg.clone() };
        let mut conv = Conversation::new(cfg, self.rt.clone(), self.mode);
        conv.ctl.remote = true;
        conv.ctl.host_ui = self.native_matrix && private;
        if private {
            *lock(&conv.ctl.memory_project) = memory::select_project(&self.rt.paths,&route,None).ok().flatten().map(|v|v.0);
        } else {
            conv.set_audience(memory::room(&self.account,chat));
        }
        if let Some(id) = self.sessions.get(&route) {
            match conv.load_routed(id, (!private).then_some(chat)) {
                Ok(_) => log(format!("{chat}: continuing session {id}")),
                Err(e) => log(format!("{chat}: could not resume session {id} ({e}); starting a new one")),
            }
        }
        self.chats.insert(chat.to_string(), Chat { conv, view: None, waiting: None, spoken_by: None, last: None });
    }

    /// The chat that a session of the map is in. If that's the owner's private one
    /// (see `route`), it's private from now on: the connector checks that again
    /// with everything it posts there.
    fn chat_of(&mut self, key: &str) -> Option<String> {
        if !key.starts_with("dm:") {
            return Some(key.into());
        }
        let owner = memory::matrix_owner(&self.rt.paths, &self.account)?;
        let chat = key.strip_prefix(&format!("dm:{}/{owner}/", self.account))?.to_string();
        if !self.out.private.contains_key(&chat) && !self.chats.contains_key(&chat) {
            if !self.native_matrix || !self.out.owner_only {
                return None;
            }
            self.out.private.insert(chat.clone(), owner);
        }
        Some(chat)
    }

    /// All chats it has talked in.
    fn known_chats(&mut self) -> std::collections::BTreeSet<String> {
        let keys: Vec<String> = self.sessions.keys().cloned().collect();
        keys.iter().filter_map(|key| self.chat_of(key)).collect()
    }

    /// Tell people which of their tasks a crash or restart cut off. It's up to
    /// them to go on, except when the safety check answers for them. No details: others may have joined the room since.
    fn tell_cut_off(&mut self) -> Vec<String> {
        let mut told = vec![];
        let mut sessions: Vec<_> = self.sessions.clone().into_iter().collect();
        sessions.sort_by_key(|(key, _)| !key.starts_with("dm:"));
        for (key, id) in sessions {
            let Some(chat) = self.chat_of(&key) else { continue };
            // A chat that's private now has another session than when it wasn't.
            if self.chats.contains_key(&chat) || self.route(&chat) != key {
                continue;
            }
            let audience = if self.out.private.contains_key(&chat) { memory::OWNER.into() } else { memory::room(&self.account, &chat) };
            if !memory::load(&self.rt.paths, &id, &audience).ok().and_then(|(m, _, _)| m.unfinished).is_some_and(|u| !u.told) {
                continue;
            }
            self.ensure_chat(&chat);
            let Some(c) = self.chats.get_mut(&chat) else { continue };
            let Some(u) = c.conv.meta.unfinished.as_mut() else { continue };
            u.told = true;
            let alone = c.conv.ctl.unattended() && c.conv.meta.alone.as_ref().is_some_and(|a| a.resumed < MAX_RESUMES);
            let saved = c.conv.save().is_ok();
            if alone && saved && self.active.is_none() {
                log(format!("{chat}: a task was cut off; going on with it"));
                self.out.say(&chat, "🔁 I was restarted in the middle of your task. I'm going on with it.", false);
                self.begin_turn(&chat, None);
                told.push(chat);
                continue;
            }
            log(format!("{chat}: a task was cut off; telling them"));
            self.out.say(&chat, "🔁 I was restarted in the middle of your last task here. Send **continue** and I'll look at what's done before I go on, or tell me something else. If you had messages waiting, send them again.", false);
            told.push(chat);
        }
        told
    }

    /// This file is there while the gateway restarts.
    fn restarting(&self) -> PathBuf {
        self.rt.paths.sessions().join("restarting")
    }

    fn remember_session(&mut self, chat: &str) {
        let Some(c) = self.chats.get(chat) else { return };
        let route = self.route(chat);
        if self.sessions.get(&route) != Some(&c.conv.meta.id) {
            self.sessions.insert(route, c.conv.meta.id.clone());
            save_sessions(&self.rt.paths.sessions().join("chats.json"), &self.sessions);
        }
    }

    // ───────────────────────────── turns ─────────────────────────────

    fn start_turn(&mut self, chat: &str, text: String) {
        self.begin_turn(chat, Some(text));
    }

    /// Without a text, it goes on with a task that was cut off.
    fn begin_turn(&mut self, chat: &str, text: Option<String>) {
        let (tx, rx) = mpsc::channel::<Ev>();
        forward(chat, rx, self.tx.clone());
        let c = self.chats.get_mut(chat).expect("chat");
        *lock(&c.conv.ctl.reminds) = self.scheduler.destination(chat);
        if let Some(text) = &text {
            c.last = Some(Last {
                session: c.conv.meta.id.clone(),
                text: text.clone(),
                typed: lock(&c.conv.ctl.original_text).clone(),
                origin: lock(&c.conv.ctl.origin).clone(),
                told: c.conv.ctl.told.load(Ordering::Relaxed),
                spoken: c.conv.ctl.spoken.load(Ordering::Relaxed),
                spoken_by: c.spoken_by.clone(),
                error: None,
            });
        }
        let began = match text {
            Some(text) => c.conv.start_turn(&text, tx, true),
            None => c.conv.go_on(tx),
        };
        match began {
            Ok(()) => {
                log(format!("{chat}: working (session {})", c.conv.meta.id));
                c.view = Some(TurnView::new(false));
                self.active = Some(chat.to_string());
                self.out.typing(chat, true);
                self.remember_session(chat);
            }
            Err(e) => {
                c.spoken_by = None;
                c.conv.ctl.told.store(false, Ordering::Relaxed);
                self.out.say(chat, &format!("⚠️ {}", render::sentence(&e)), false);
                self.told_done(Err(e));
                self.next_in_queue();
            }
        }
    }

    fn on_agent(&mut self, chat: &str, ev: Ev) {
        let revoked = self.out.private.get(chat).is_some_and(|owner|
            memory::matrix_owner(&self.rt.paths, &self.account).as_ref() != Some(owner));
        if revoked || self.dropped_private.contains(chat) {
            match ev {
                Ev::Done { msgs, summary, used, .. } => {
                    if let Some(mut c) = self.chats.remove(chat) {
                        let _ = c.conv.finish_status(msgs,summary,&used,false);
                    }
                    self.out.private.remove(chat);
                    self.dropped_private.remove(chat);
                    self.told_done(Err("who can read the chat changed, so the agent stopped".into()));
                    self.active = None;
                    self.next_in_queue();
                }
                _ => {
                    if let Some(c) = self.chats.get_mut(chat) {
                        c.waiting = None;
                        c.conv.ctl.cancel.store(true, Ordering::SeqCst);
                    }
                }
            }
            return;
        }
        if let Ev::Done { msgs, summary, error, rounds, used, .. } = ev {
            self.finish(chat, msgs, summary, error, rounds, used);
            return;
        }
        let Some(c) = self.chats.get_mut(chat) else { return };
        let Some(v) = c.view.as_mut() else { return };
        v.last_active = Instant::now();
        let mut milestone = None;
        match ev {
            Ev::Delta(d) => v.text.push_str(&d),
            Ev::Retract => v.text.clear(),
            Ev::GoingOn { answer } => {
                let said = std::mem::take(&mut v.text);
                if !said.trim().is_empty() {
                    v.steps.push(Step::Said(said.trim().to_string()));
                }
                v.report = Some(answer).filter(|a| !a.is_empty());
                v.dirty = true;
            }
            Ev::ToolStart { id, verb, detail, depth } => {
                let said = std::mem::take(&mut v.text);
                if !said.trim().is_empty() {
                    v.steps.push(Step::Said(said.trim().to_string()));
                }
                v.running.insert(id.clone(), Instant::now());
                v.steps.push(Step::Tool { id, verb, detail, depth, state: StepState::Running, summary: String::new() });
                v.dirty = true;
            }
            Ev::ToolEnd { id, ok, summary, .. } => {
                v.running.remove(&id);
                if let Some(Step::Tool { state, summary: s, .. }) = v.steps.iter_mut().rev().find(|s| matches!(s, Step::Tool { id: i, .. } if *i == id)) {
                    *state = if ok { StepState::Ok } else { StepState::Failed };
                    *s = summary;
                }
                v.dirty = true;
            }
            Ev::Ask(a) => {
                log(format!("{chat}: asking: {}", a.title));
                self.out.typing(chat, false);
                let text = render::approval(&a.title, &a.body, &a.reason, &a.diff, a.always.as_deref(), a.turn.as_deref());
                let req = self.out.say(chat, &text, false);
                self.out.waiting_for.insert(req, (chat.to_string(), Purpose::Approval));
                c.waiting = Some(Waiting::Approval { admin: a.title == crate::tools::ADMIN, reply: a.reply, always: a.always.is_some(), turn: a.turn.is_some(), req, msg: None });
            }
            Ev::Question(q) => {
                self.out.typing(chat, false);
                self.out.say(chat, &render::question(&q.question, &q.options), false);
                c.waiting = Some(Waiting::Question { reply: q.reply, options: q.options });
            }
            Ev::File(f) => self.out.file(chat, f),
            Ev::Todos(t) => {
                if v.started.elapsed() >= MILESTONES_AFTER {
                    milestone = render::milestone(&v.todos, &t, v.started.elapsed());
                }
                v.todos = t;
                v.dirty = true;
            }
            Ev::Info(i) => {
                log(format!("{chat}: {}", crate::session::clip(&i, 200)));
                v.steps.push(Step::Note(format!("ℹ️ {i}")));
                v.dirty = true;
            }
            Ev::Warn(w) => {
                log(format!("{chat}: warning: {}", crate::session::clip(&w, 200)));
                v.steps.push(Step::Note(format!("⚠️ {w}")));
                v.dirty = true;
            }
            Ev::Interjected(_) => {
                v.steps.push(Step::Note("👀 read your new message".into()));
                v.dirty = true;
            }
            Ev::Compacted { turns } => {
                log(format!("{chat}: compacted {}", if turns == 0 { "the current task's earlier steps".into() } else { render::plural(turns, "earlier turn") }));
                v.steps.push(Step::Note(if turns == 0 { "🗜️ compacted earlier steps to save context".into() } else { format!("🗜️ compacted {} into a summary", render::plural(turns, "earlier turn")) }));
                v.dirty = true;
                v.prompt = 0;
            }
            Ev::Usage { last_prompt, .. } => v.prompt = last_prompt,
            Ev::Checked { answer, report } => {
                v.text = with_report(&mut v.steps, &answer, &report);
                v.report = None;
                v.dirty = true;
            }
            Ev::Thinking(_) | Ev::ToolOutput { .. } | Ev::Done { .. } => {}
        }
        // A real message, so the phone says how a long task is going.
        if let Some(m) = milestone {
            self.out.say(chat, &m, false);
            self.card_below(chat);
        }
    }

    fn finish(&mut self, chat: &str, msgs: Vec<Value>, summary: String, error: Option<String>, rounds: usize, used: RunUsage) {
        let Some(c) = self.chats.get_mut(chat) else { return };
        let Some(v) = c.view.take() else { return };
        c.waiting = None;
        if let Err(e) = c.conv.finish_status(msgs, summary, &used, error.is_none()) {
            log(format!("{chat}: could not save the session: {e}"));
        }
        if !v.compacting && let Some(last) = &mut c.last {
            last.error = error.clone();
        }
        let queued = c.conv.take_queued();
        // If more messages wait, one of them may be the spoken one.
        let spoken_by = if v.compacting || !queued.is_empty() { None } else { c.spoken_by.take() };
        self.out.typing(chat, false);
        let stopped = error.as_deref() == Some("cancelled");
        let took = render::fmt_elapsed(v.started.elapsed());
        match &error {
            None => log(format!("{chat}: done in {took} ({})", render::plural(rounds, "round"))),
            Some(e) => log(format!("{chat}: ended after {took}: {e}")),
        }
        // The answer goes out first: under a rate limit, the final progress
        // edit is the one that can wait.
        // If it was asked to go on and never got to report again, the report from before counts.
        let answer = v.report.as_deref().filter(|_| error.is_some() || v.text.trim().is_empty()).unwrap_or(v.text.trim());
        if !answer.is_empty() {
            self.out.say(chat, answer, false);
        }
        if let Some(owner) = spoken_by.filter(|_| error.is_none()) {
            self.start_speech(chat, owner, answer);
        }
        match error.as_deref() {
            None if v.compacting => {
                self.out.say(chat, "🗜️ Compacted older turns into a summary.", true);
            }
            None => {}
            Some("cancelled") if queued.is_empty() => {
                self.out.say(chat, "⏹️ Stopped. Send a message to continue or change direction, or `!retry`.", true);
            }
            Some("cancelled") => {}
            Some(e) => {
                let again = if v.compacting { "" } else { retry_hint(e) };
                self.out.say(chat, &format!("⚠️ {e}{again}"), false);
            }
        }
        // The rest of the steps go to the thread (after the answer: they don't
        // notify). If the card isn't posted yet, they wait for it.
        let rest = if self.steps == StepsView::Thread && self.threads { render::step_messages(&v.steps, v.threaded, true).0 } else { vec![] };
        if let Progress::Sent(card) = &v.progress
            && card.account == self.account && card.owner.as_ref() == self.out.private.get(chat)
        {
            for m in &rest {
                self.out.say_in_thread(chat, &card.id, m);
            }
        }
        if !v.compacting {
            let (phase, outcome) = match &error {
                None => (Phase::Done { rounds }, Outcome::Done),
                Some(_) if stopped => (Phase::Stopped, Outcome::Stopped),
                Some(_) => (Phase::Failed, Outcome::Failed),
            };
            let last = v.render(&phase);
            match &v.progress {
                Progress::Sent(card) => self.finish_card(card, outcome, last),
                Progress::Sending(req) => {
                    if let Some((_, Purpose::Progress { last: l, thread, .. })) = self.out.waiting_for.get_mut(req) {
                        *l = Some((outcome, last));
                        *thread = rest;
                    }
                }
                Progress::NotSent | Progress::Failed => {}
            }
        }
        if !v.compacting {
            self.told_done(match error.as_deref() {
                None => Ok(answer.to_string()),
                Some("cancelled") => Err("the user stopped it".into()),
                Some(e) => Err(format!("it ended early: {e}")),
            });
        }
        self.active = None;
        self.remember_session(chat);
        // Messages that arrived after the agent's last step (or right after a !stop).
        if !queued.is_empty() {
            let text = self.chats[chat].conv.as_one(queued);
            self.start_turn(chat, text);
            return;
        }
        self.next_in_queue();
    }

    fn next_in_queue(&mut self) {
        // A job can end during a chat's turn. One chat turn at a time.
        if self.active.is_some() {
            return;
        }
        let Some((chat, text, id)) = self.queue.pop_front() else { return };
        self.apply_origin(&chat,&id);
        self.told_next(&chat, &id);
        self.start_turn(&chat,text);
    }

    /// The user's reply to a pending approval or question.
    fn answer(&mut self, chat: &str, text: &str, msg: Option<&str>) {
        let Some(c) = self.chats.get_mut(chat) else { return };
        if let Some(Waiting::Approval { admin: true, always, .. }) = &c.waiting {
            let typed = msg.and_then(|id| self.origins.get(id)).is_some_and(|(_,_,raw,voice)| !voice && raw.trim() == text);
            let said = text.to_ascii_lowercase();
            // Declining is always safe, also with a reaction.
            let allowed = matches!(said.as_str(), "n" | "no") || typed && (matches!(said.as_str(), "y" | "yes") || *always && said == "a");
            if !allowed {
                self.out.say(chat, "Type y or n, or a only if offered.", true);
                return;
            }
        }
        match c.waiting.take() {
            Some(Waiting::Approval { reply, always, turn, .. }) => {
                let d = match render::parse_approval(text, always, turn) {
                    Answer::Yes => Decision::Yes,
                    Answer::Turn => Decision::Turn,
                    Answer::Always => Decision::Always,
                    Answer::No => Decision::No(None),
                    Answer::Instead(t) => Decision::No(Some(t)),
                };
                let _ = reply.send(d);
            }
            Some(Waiting::Question { reply, options }) => {
                let _ = reply.send(Some(render::parse_choice(text, &options)));
            }
            None => return,
        }
        if let Some(id) = msg {
            self.out.react(chat, id, "👌");
        }
        self.out.typing(chat, true);
    }

    // ───────────────────────────── commands ─────────────────────────────

    /// The last message once more, in the user's own words: they're what the
    /// safety check goes by. What was done for it stays, and the agent is told.
    fn retry(&mut self, chat: &str, more: &str) {
        let c = self.chats.get_mut(chat).expect("chat");
        let last = c.last.clone().filter(|l| l.session == c.conv.meta.id);
        let why_not = if self.active.as_deref() == Some(chat) {
            Some("I'm still working on it. `!stop` first.")
        } else if self.active.is_some() {
            Some("I'm busy right now; try again when I'm done.")
        } else if last.is_none() {
            Some("There's no message to try again in this session since I started. Send it once more.")
        } else {
            None
        };
        if let Some(why_not) = why_not {
            self.out.say(chat, why_not, true);
            return;
        }
        let mut last = last.expect("checked above");
        if !more.is_empty() {
            last.text = format!("{}\n\n{more}", last.text);
            last.typed = Some(last.typed.map_or_else(|| more.to_string(), |t| format!("{t}\n\n{more}")));
            last.told = false; // Now the user asks for it.
        }
        let ended = match last.error.as_deref() {
            None => "You answered it, and they want another try: a better answer, not the same one.".to_string(),
            Some("cancelled") => "They stopped you before you were done.".into(),
            Some(e) => format!("It ended early with an error: {}.", render::clip(e, 300)),
        };
        c.conv.reminders.push(format!("The user sent !retry: this is their last message again. {ended} What you did for it is still done, as the history shows. Look at what's really there before you change anything, and don't repeat a step that already worked."));
        c.conv.ctl.told.store(last.told, Ordering::Relaxed);
        *lock(&c.conv.ctl.original_text) = last.typed;
        *lock(&c.conv.ctl.origin) = last.origin;
        c.conv.ctl.spoken.store(last.spoken, Ordering::Relaxed);
        c.spoken_by = last.spoken_by;
        self.start_turn(chat, last.text);
    }

    fn command(&mut self, chat: &str, name: &str, args: &str) {
        if name == "retry" {
            return self.retry(chat, args);
        }
        let busy_here = self.active.as_deref() == Some(chat);
        let busy_elsewhere = self.active.is_some() && !busy_here;
        let stopping_voice = name == "stop" && (self.voice.cancel(Some(chat)) | self.speech.cancel(Some(chat)));
        let paths = self.rt.paths.clone();
        let route = self.route(chat);
        let private = self.out.private.contains_key(chat);
        let c = self.chats.get_mut(chat).expect("chat");
        let reply: String = match name {
            "help" => render::help(&crate::commands::list(&self.rt)),
            "stop" => {
                let before = self.queue.len();
                self.queue.retain(|(ch, ..)| ch != chat);
                let dropped = before - self.queue.len() + c.conv.take_queued().len();
                let dropped_note = dropped_message(dropped);
                c.spoken_by = None;
                if busy_here {
                    c.conv.ctl.cancel.store(true, Ordering::SeqCst);
                    match c.waiting.take() {
                        Some(Waiting::Approval { reply, .. }) => {
                            let _ = reply.send(Decision::No(None));
                        }
                        Some(Waiting::Question { reply, .. }) => {
                            let _ = reply.send(None);
                        }
                        None => {}
                    }
                    format!("⏹️ Stopping…{dropped_note}")
                } else if stopping_voice {
                    format!("⏹️ Stopping…{dropped_note}")
                } else if dropped != 0 {
                    dropped_note.trim().into()
                } else {
                    "Nothing to stop: I'm not working on anything here.".into()
                }
            }
            "voice" => {
                let said = self.speech.switch(chat, args);
                if !self.speech.wanted(chat, true) {
                    c.spoken_by = None;
                    self.speech.cancel(Some(chat));
                }
                said
            }
            "cost" => render::cost(&c.conv.meta, &c.conv.tool_bytes(), crate::llm::ezllm::known(&c.conv.cfg).and_then(|ez| Some((ez, crate::llm::ezllm::spent(&c.conv.cfg, &c.conv.meta.id)?)))),
            "status" => {
                let soul = self.rt.soul().name;
                let live = c.view.as_ref().filter(|_| busy_here).map_or(0, |v| v.prompt);
                let est = (crate::llm::context::estimate_tokens(&c.conv.msgs) as u64).max(live);
                let limits = crate::llm::Limits::of(&c.conv.cfg);
                let mode = c.conv.ctl.mode();
                let now = if let Some(v) = c.view.as_ref().filter(|_| busy_here) { render::now_doing(&v.steps, v.started.elapsed(), &v.live(c.waiting.is_some())) } else if busy_here { "working on your request".to_string() } else if self.voice.working_in(chat) { "transcribing a voice note".into() } else if busy_elsewhere { "busy in another room".into() } else { "idle".into() };
                let now = if self.scheduler.busy() { format!("{now} · a scheduled job is running") } else { now };
                let title = if c.conv.meta.title.is_empty() { "(new)".to_string() } else { render::escape(&c.conv.meta.title) };
                let ctl = &c.conv.ctl;
                let full = ctl.full_on();
                let mut lines = vec![
                    format!("🤖 **{}** · ezharness {} over {}", render::escape(&soul), env!("CARGO_PKG_VERSION"), self.network),
                    String::new(),
                    format!("⏱️ Now: {now}{}", if self.queue.is_empty() { String::new() } else { format!(" · {} waiting", render::plural(self.queue.len(), "message")) }),
                    format!("🚦 Mode: **{}**, {}", mode.label().to_uppercase(), render::mode_in_short(mode, private)),
                    // It ends with a restart, so say so: a restart is easy to miss.
                    format!("{} Access: {}{}", if full { "🔓" } else { "🔒" }, ctl.permissions_now(), if full { ", until `!permissions off` or a restart" } else { "" }),
                    String::new(),
                    format!("🧠 Model: {} · effort **{}**", render::code(&c.conv.cfg.model), crate::llm::effort_label(&c.conv.cfg).unwrap_or_else(|| "the model's own".into())),
                ];
                lines.extend(crate::llm::ezllm::label(&c.conv.cfg).map(|l| format!("🔀 Gateway: {}", render::escape(&l))));
                lines.push(render::context(limits, Some(est)));
                lines.extend(c.conv.meta.usage_line().map(|u| format!("🧮 Tokens: {u}")));
                lines.extend([
                    String::new(),
                    format!("💬 Session: **{title}** · {} · {}", render::plural(c.conv.meta.turns, "turn"), render::code(&c.conv.meta.id)),
                    format!("📁 Workspace: {} · sandbox {}", render::code(&crate::paths::tilde(&self.rt.paths.root)), self.rt.sandbox.backend.label()),
                ]);
                render::lines(&lines)
            }
            "new" if busy_here => "I'm in the middle of something. `!stop` first.".into(),
            "new" => {
                if let Err(e) = c.conv.reset() {
                    log(format!("{chat}: {e}"));
                }
                let model = format!("🧠 Model: {} · effort {}", render::code(&c.conv.cfg.model), c.conv.cfg.reasoning_effort.as_deref().unwrap_or("the model's own"));
                let context = render::context(crate::llm::Limits::of(&c.conv.cfg), None);
                self.remember_session(chat);
                let mut lines = vec![
                    "🆕 **New session**".to_string(),
                    String::new(),
                    model,
                    context,
                    format!("🗣️ Voice replies: {}", self.speech.setting(chat)),
                ];
                if let Some(to) = self.scheduler.destination(chat) {
                    let now = crate::jobs::now();
                    let job = crate::jobs::Store::new(&self.rt.paths).and_then(|s| s.upcoming(&to, now)).ok().flatten();
                    let reminders = crate::reminders::list(&self.rt.paths, Some(&to)).map(|r| r.len()).unwrap_or(0);
                    lines.push(format!("⏰ Next job: {} · {}", job.unwrap_or_else(|| "none".into()), render::plural(reminders, "reminder")));
                }
                lines.push(format!("📦 ezharness {}", env!("CARGO_PKG_VERSION")));
                lines.push(String::new());
                lines.push("What's next?".into());
                render::lines(&lines)
            }
            "mode" if args.is_empty() => {
                let m = c.conv.ctl.mode();
                format!("🚦 Mode: **{}**, {}.\n\nSwitch with `!mode auto`, `!mode ask` or `!mode plan`.", m.label().to_uppercase(), m.describe_for(private))
            }
            "mode" => {
                match Mode::parse(args) {
                    Some(m) => {
                        c.conv.ctl.set_mode(m);
                        format!("🚦 Mode: **{}**, {}.", m.label().to_uppercase(), m.describe_for(private))
                    }
                    None => format!("Unknown mode {}: use auto, ask or plan.", render::code(args)),
                }
            }
            "permissions" if !private => "Full access is only for your verified private chat.".into(),
            "permissions" => c.conv.ctl.permissions(args, "!permissions"),
            "model" => {
                let listed = crate::llm::ezllm::known(&c.conv.cfg).map(|ez| ez.cards.keys().cloned().collect::<Vec<_>>()).unwrap_or_default();
                if !args.is_empty() {
                    c.conv.cfg.model = args.to_string();
                }
                render::model(&c.conv.cfg.model, !args.is_empty(), busy_here, &listed)
            }
            "effort" => {
                let all = crate::config::EFFORTS.join("`, `");
                match crate::config::effort(args) {
                    _ if args.is_empty() => format!("💭 Effort: **{}**.\n\nSwitch with `!effort` and `{all}` or `off`.", c.conv.cfg.reasoning_effort.as_deref().unwrap_or("the model's own")),
                    Some(e) => {
                        let shown = e.clone().unwrap_or_else(|| "the model's own".into());
                        c.conv.cfg.reasoning_effort = e;
                        format!("💭 Effort: **{shown}**{}", if busy_here { " (from the next turn)." } else { "." })
                    }
                    None => format!("Unknown effort {}: use `{all}` or `off`.", render::code(args)),
                }
            }
            "todo" => {
                let todos = lock(&c.conv.ctl.todos).clone();
                if todos.is_empty() { "No task list right now.".into() } else { render::todo(&todos) }
            }
            "diff" => diff_message(&self.rt),
            "undo" if busy_here => "I'm in the middle of something. `!stop` first.".into(),
            "undo" => match lock(&c.conv.ctl.checkpoints).undo() {
                None => "Nothing to undo: I haven't changed any files in this session.".into(),
                Some(u) => {
                    let mut parts = vec![];
                    if !u.restored.is_empty() {
                        parts.push(format!("restored {}", u.restored.iter().map(|p| render::code(&self.rt.jail.rel(p))).collect::<Vec<_>>().join(", ")));
                    }
                    if !u.deleted.is_empty() {
                        parts.push(format!("deleted {}", u.deleted.iter().map(|p| render::code(&self.rt.jail.rel(p))).collect::<Vec<_>>().join(", ")));
                    }
                    for (p, e) in &u.failed {
                        parts.push(format!("couldn't restore {}: {}", render::code(&self.rt.jail.rel(p)), render::escape(e)));
                    }
                    format!("↩️ Undid my last turn's file edits: {}. (Effects of shell commands aren't tracked.)", parts.join("; "))
                }
            },
            "compact" if busy_here || busy_elsewhere => "I'm busy right now; try again when I'm done.".into(),
            "compact" => {
                let (tx, rx) = mpsc::channel::<Ev>();
                forward(chat, rx, self.tx.clone());
                match c.conv.start_compact(args.to_string(), tx) {
                    Ok(()) => {
                        c.view = Some(TurnView::new(true));
                        self.active = Some(chat.to_string());
                        "🗜️ Compacting older turns…".into()
                    }
                    Err(e) => render::sentence(&e),
                }
            }
            "memory" if !self.out.private.contains_key(chat) => "Memory is available in your verified private chat with the linked owner account. Check the link with ezharness memory status in the terminal.".into(),
            "memory" => crate::providers::command(&self.rt, &self.cfg, args, Some(&route)).unwrap_or_else(|e| e),
            "project" if !self.out.private.contains_key(chat) => "Project memory is available in your verified private chat.".into(),
            "project" if busy_here => "Wait for the current turn to finish before changing project.".into(),
            "project" => match memory::select_project(&paths,&route,(!args.is_empty()).then_some(args)) {
                Ok(Some((project,name))) => {
                    *lock(&c.conv.ctl.memory_project) = Some(project);
                    format!("Memory project: {}. `!project all` goes back to all of them.", render::escape(&name))
                }
                Ok(None) => {
                    *lock(&c.conv.ctl.memory_project) = None;
                    "Memory project: all of them. Narrow it with `!project <name>`.".into()
                }
                Err(e) => e,
            },
            "sessions" => {
                let list = session::list_scoped(&paths,&c.conv.meta.audience);
                if list.is_empty() {
                    "No saved sessions yet.".into()
                } else {
                    let mut s = String::from("🗂️ **Recent sessions**\n\n");
                    for (i, m) in list.iter().take(10).enumerate() {
                        let here = if m.id == c.conv.meta.id { " · 👈 **you're here**" } else { "" };
                        let title = if m.title.is_empty() { "(no title)".into() } else { render::escape(&render::clip(&m.title, 60)) };
                        s.push_str(&format!("{}. {title} · {} · {}{here}\n", i + 1, render::plural(m.turns, "turn"), session::ago(m.updated)));
                    }
                    s + "\nGo on with one here: `!resume 2`"
                }
            }
            "resume" if busy_here => "I'm in the middle of something. `!stop` first.".into(),
            "resume" if args.is_empty() => "Which one? See `!sessions`, then `!resume <number>`.".into(),
            "resume" => match session::resolve_scoped(&paths, args, &c.conv.meta.audience) {
                None => format!("No session matches {}. See `!sessions`.", render::code(args)),
                Some(m) => match c.conv.load(&m.id) {
                    Ok(note) => {
                        let title = render::escape(&c.conv.meta.title);
                        let turns = c.conv.meta.turns;
                        let note = note.map(|n| format!("\n\n⚠️ {}", render::sentence(&n))).unwrap_or_default();
                        self.remember_session(chat);
                        format!("▶️ Continuing **{title}** ({}, last active {}).{note}", render::plural(turns, "turn"), session::ago(m.updated))
                    }
                    Err(e) => format!("Couldn't load it: {}", render::escape(&e)),
                },
            },
            _ => render::help(&[]),
        };
        self.out.say(chat, &reply, true);
    }

    fn shutdown(&mut self, rx: &Receiver<Input>) {
        log("shutting down".into());
        self.shutdown_jobs();
        self.voice.cancel(None);
        self.speech.cancel(None);
        let _ = crate::paths::write_atomic(&self.restarting(), b"");
        let mut dropped = HashMap::new();
        for (chat, _, _) in self.queue.drain(..) {
            *dropped.entry(chat).or_insert(0) += 1;
        }
        for (chat, c) in &self.chats {
            let count = c.conv.take_queued().len();
            if count > 0 {
                *dropped.entry(chat.clone()).or_insert(0) += count;
            }
        }
        let mut notify = self.known_chats();
        notify.extend(dropped.keys().cloned());
        for chat in notify {
            let note = dropped_message(dropped.get(&chat).copied().unwrap_or_default());
            self.out.say(&chat, &format!("🔄 I'm restarting or shutting down. I'll tell you when I'm back.{note}"), false);
        }
        if let Some(chat) = self.active.clone()
            && let Some(c) = self.chats.get(&chat)
        {
            // What it was doing stays saved as it is now, for after the restart.
            *lock(&c.conv.ctl.journal) = None;
            c.conv.ctl.cancel.store(true, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(Input::Agent(ch, ev @ Ev::Done { error: None, .. })) => {
                        self.on_agent(&ch, ev);
                        break;
                    }
                    Ok(Input::Agent(_, Ev::Done { .. })) => break,
                    Ok(Input::Conn(generation, msg @ (In::Sent { .. } | In::Error { .. }))) if generation == self.out.conn.generation => self.on_connector(msg),
                    _ => {}
                }
            }
        }
        if let Some(chat) = self.active.take()
            && let Some(v) = self.chats.get_mut(&chat).and_then(|c| c.view.take())
        {
            match v.progress {
                Progress::Sent(card) => self.finish_card(&card, Outcome::Interrupted, Outcome::Interrupted.message().into()),
                Progress::Sending(req) => {
                    if let Some((_, Purpose::Progress { last, .. })) = self.out.waiting_for.get_mut(&req) {
                        *last = Some((Outcome::Interrupted, Outcome::Interrupted.message().into()));
                    }
                }
                _ => {}
            }
        }
        // Let a final send/edit acknowledge before closing the connector.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && self.out.waiting_for.values().any(|(_, p)|
            matches!(p, Purpose::Progress { .. } | Purpose::CardEdit { .. }))
        {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Input::Conn(generation, msg @ (In::Sent { .. } | In::Error { .. }))) if generation == self.out.conn.generation => self.on_connector(msg),
                Ok(Input::ConnExit(_)) => break,
                _ => {}
            }
        }
        for c in self.chats.values_mut() {
            let _ = c.conv.save();
        }
        self.out.conn.shutdown();
    }
}

pub(crate) use render::{escape as escape_text, plural};

fn dropped_message(count: usize) -> String {
    if count == 0 {
        String::new()
    } else {
        format!(" Discarded {} waiting to be processed. Send them again to retry.", render::plural(count, "message"))
    }
}

/// The answer, and how the project's checks ended. Running those made the
/// answer look like just another step: it isn't.
fn with_report(steps: &mut Vec<Step>, answer: &str, report: &str) -> String {
    if let Some(i) = steps.iter().rposition(|s| matches!(s, Step::Said(_)))
        && steps[i] == Step::Said(answer.to_string())
    {
        steps.remove(i);
    }
    format!("{answer}\n\n{report}")
}

/// Pass a turn's events to the main loop, tagged with the chat.
fn forward(chat: &str, rx: Receiver<Ev>, main: Sender<Input>) {
    let chat = chat.to_string();
    std::thread::spawn(move || {
        for ev in rx {
            if main.send(Input::Agent(chat.clone(), ev)).is_err() {
                break;
            }
        }
    });
}

fn diff_message(rt: &Runtime) -> String {
    if !crate::git::is_repo(rt) {
        return "This workspace isn't a git repository, so I can't show a diff.".into();
    }
    let stat = crate::git::diff_stat(rt).unwrap_or_default();
    if stat.trim().is_empty() {
        return "✨ No uncommitted changes.".into();
    }
    let mut s = format!("📝 **Uncommitted changes**\n\n```\n{}\n```", stat.trim_end().replace("```", "ˋˋˋ"));
    if let Some(d) = crate::git::diff(rt).filter(|d| !d.trim().is_empty()) {
        let lines: Vec<&str> = d.lines().collect();
        let shown = lines.iter().take(150).copied().collect::<Vec<_>>().join("\n").replace("```", "ˋˋˋ");
        s.push_str(&format!("\n\n```diff\n{shown}\n```"));
        if lines.len() > 150 {
            s.push_str(&format!("\n_… {} more lines_", lines.len() - 150));
        }
    }
    s
}

pub(crate) fn parse_allow(s: &str) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for x in s.split([',', ' ', '\n', '\t']).map(str::trim).filter(|x| !x.is_empty()) {
        if !v.iter().any(|y| y == x) {
            v.push(x.to_string());
        }
    }
    v
}

pub(crate) fn valid_user_id(s: &str) -> bool {
    s.starts_with('@') && s.len() > 3 && s[1..].contains(':') && !s.chars().any(char::is_whitespace)
}

/// The connector to run.
struct Chosen {
    exe: PathBuf,
    /// What it needs to see inside its sandbox (see `Connector::show`).
    show: PathBuf,
    state: PathBuf,
    /// The plugin it comes from, if it isn't a Matrix connector.
    plugin: Option<String>,
}

/// `--connector`, else `EZHARNESS_GATEWAY_CONNECTOR`, else `ezharness-matrix`.
/// `plugin:NAME` means the connector of that enabled plugin.
fn choose_connector(flag: Option<PathBuf>, rt: &Runtime) -> Result<Chosen, String> {
    let wanted = connector_setting(flag);
    let connectors = rt.paths.home.join("connectors");
    let Some(name) = wanted.as_ref().and_then(|w| w.to_str()).and_then(|w| w.strip_prefix("plugin:")) else {
        let exe = find_connector(wanted)?;
        return Ok(Chosen { show: exe.clone(), exe, state: connectors.join("matrix"), plugin: None });
    };
    let Some((p, exe)) = rt.plugins.current().iter().find(|p| p.name == name).and_then(|p| Some((p.clone(), p.connector.clone()?))) else {
        let off = rt.notices.iter().find(|n| n.starts_with(&format!("plugin {name} ")));
        return Err(off.cloned().unwrap_or_else(|| format!("no enabled plugin {name:?} with a connector (see `ezharness plugins list`)")));
    };
    // Someone else's program, facing the internet: never without isolation.
    if rt.sandbox.backend != crate::sandbox::Backend::Bwrap {
        return Err(format!("the connector of plugin {name} only runs inside bubblewrap, and this run's sandbox is: {}", rt.sandbox.backend.label()));
    }
    let state = connectors.join(format!("plugin-{name}"));
    std::fs::create_dir_all(&state).and_then(|_| crate::os::set_mode(&state, 0o700)).map_err(|e| format!("{}: {e}", state.display()))?;
    Ok(Chosen { exe, show: p.dir, state, plugin: Some(name.to_string()) })
}

pub(crate) fn connector_setting(flag: Option<PathBuf>) -> Option<PathBuf> {
    flag.or_else(|| std::env::var_os("EZHARNESS_GATEWAY_CONNECTOR").map(PathBuf::from))
}

pub(crate) fn find_connector(wanted: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(p) = wanted {
        return p.real().map_err(|e| format!("connector {}: {e}", p.display()));
    }
    // With `.exe` on Windows.
    let file = format!("{CONNECTOR}{}", std::env::consts::EXE_SUFFIX);
    let beside = std::env::current_exe().ok().and_then(|me| me.parent().map(|d| d.join(&file)));
    let on_path = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).map(|d| d.join(&file)).collect::<Vec<_>>();
    beside
        .into_iter()
        .chain(on_path)
        .find(|p| p.is_file())
        .and_then(|p| p.real().ok())
        .ok_or_else(|| format!("can't find {CONNECTOR}. Build it with `cargo build --release --workspace` (it lands next to ezharness), or pass --connector PATH"))
}

fn load_sessions(path: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save_sessions(path: &Path, map: &HashMap<String, String>) {
    if let Ok(s) = serde_json::to_string_pretty(map) {
        let _ = crate::paths::write_atomic(path, s.as_bytes());
    }
}

fn safe_file_name(name: &str) -> String {
    let base = Path::new(name).file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let mut s: String = base.chars().map(|c| if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    s = s.trim_start_matches('.').to_string();
    if s.is_empty() {
        s = "file".into();
    }
    // File systems count bytes, up to 255. The end says what kind of file it is.
    let (stem, ext) = s.rsplit_once('.').filter(|(stem, ext)| !stem.is_empty() && ext.len() <= 16).map_or((s.as_str(), String::new()), |(stem, ext)| (stem, format!(".{ext}")));
    format!("{}{ext}", &stem[..session::floor_char(stem, 120)])
}

fn human_size(n: u64) -> String {
    match n {
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{} KB", n.div_ceil(1 << 10)),
        n => format!("{n} bytes"),
    }
}

fn log(msg: String) {
    let t = session::local(session::now());
    eprintln!("{:02}:{:02}:{:02} {msg}", t.hour, t.min, t.sec);
}

/// A request the provider refused (a 4xx other than a timeout or rate limit) usually fails the
/// same way again, so point at a fresh session too.
fn retry_hint(error: &str) -> &'static str {
    let refused = error.strip_prefix("HTTP 4").is_some_and(|rest| !rest.starts_with("08") && !rest.starts_with("29"));
    if refused { "\n\nSend `!retry` to try again, or `!new` to start fresh if it fails the same way." } else { "\n\nSend `!retry` to try again." }
}

#[cfg(test)]
mod tests {
    #[test]
    fn refused_requests_point_at_new() {
        assert!(super::retry_hint("HTTP 400: Prompt text cannot contain a NUL").contains("`!new`"));
        for e in ["HTTP 429: slow down", "HTTP 408: timeout", "HTTP 503: busy", "request failed: io"] {
            assert!(!super::retry_hint(e).contains("`!new`"), "{e}");
        }
    }

    use super::*;
    #[cfg(unix)]
    use crate::session::TodoStatus;

    /// A connector that takes files, except ones called "no", and that a file
    /// called "crash" crashes.
    const PRETEND: &str = r#"
echo '{"type":"ready","protocol":1,"files":true}'
while read -r line; do
  echo "$line" >> "$2/got"
  case "$line" in *'"type":"file"'*) ;; *) continue ;; esac
  req=$(echo "$line" | sed 's/.*"req":\([0-9]*\).*/\1/')
  path=$(echo "$line" | sed 's/.*"path":"\([^"]*\)".*/\1/')
  case "$line" in
    *'"name":"no"'*) echo '{"type":"error","req":'$req',"message":"too large"}' ;;
    *'"name":"crash"'*) exit 1 ;;
    *) cat "$path" >> "$2/arrived"; echo '{"type":"sent","req":'$req',"id":"$1"}' ;;
  esac
done
"#;

    /// A gateway with the pretend connector, not started yet.
    pub(super) fn gateway(rt: Runtime, state: &Path) -> (Gateway, Receiver<Input>) {
        std::fs::create_dir_all(state).unwrap();
        std::fs::write(state.join("serve"), PRETEND).unwrap(); // `sh serve --state DIR`
        let (tx, rx) = mpsc::channel();
        let gw = Gateway {
            out: Outbox { conn: Connector::new("/bin/sh".into(), "/bin/sh".into(), state.into(), vec![]), max_len: DEFAULT_MAX_LEN, waiting_for: HashMap::new(), private: HashMap::new(), owner_only: false },
            sessions: HashMap::new(),
            cfg: AiConfig::default(),
            rt: Arc::new(rt),
            mode: Mode::Auto,
            allow: vec![],
            tx,
            network: "Test".into(),
            account: String::new(),
            native_matrix: false,
            dropped_private: Default::default(),
            origins: HashMap::new(),
            reaction_approvals: false,
            threads: false,
            files: false,
            steps: StepsView::Card,
            chats: HashMap::new(),
            active: None,
            queue: VecDeque::new(),
            scheduler: scheduled::Scheduler::default(),
            voice: voice::Voice::default(),
            speech: speech::Speech::default(),
            told: told::Told::default(),
        };
        (gw, rx)
    }

    #[test]
    fn jobs_use_a_fresh_research_turn_and_private_delivery() {
        use crate::jobs::{self, Destination, Store};
        use crate::sandbox::{Backend, Sandbox};
        use crate::config::SandboxPref;
        use serde_json::json;

        let (mut rt, _, base) = crate::tools::tests::test_rt("gateway-jobs");
        rt.sandbox = Sandbox::detect(SandboxPref::Bwrap, &rt.paths.root, &rt.paths.tool_cache(), &[], &[], true).project(&rt.paths.state);
        if rt.sandbox.backend != Backend::Bwrap {
            eprintln!("skipping the gateway job test: bubblewrap is unavailable");
            return;
        }
        let plugin = rt.paths.home.join("plugins/tavily");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("search"), "#!/bin/sh\nprintf 'Example source\\n'\n").unwrap();
        crate::os::set_mode(plugin.join("search"), 0o755).unwrap();
        std::fs::write(plugin.join("plugin.json"), r#"{"name":"tavily","description":"Test research","tools":[{"name":"search","description":"Test search","run":"search","access":"network","input":{"type":"object"}}]}"#).unwrap();
        crate::plugins::tests::approve_for_test(&rt.paths.home, "tavily");
        std::fs::write(rt.paths.root.join("AGENTS.md"), "Private workspace instructions.").unwrap();

        let state = base.join("connector");
        let (mut gw, rx) = gateway(rt, &state);
        gw.scheduler.enabled = true;
        gw.allow.push("@alice:test".into());
        std::fs::write(state.join("serve"), r#"
echo '{"type":"ready","protocol":1,"account":"@bot:test","network":"Matrix","jobs":true}'
while read -r line; do
  printf '%s\n' "$line" >> "$2/got"
  case "$line" in
    *'"type":"private_send"'*)
      req=$(printf '%s\n' "$line" | sed 's/.*"req":\([0-9]*\).*/\1/')
      echo '{"type":"sent","req":'"$req"',"id":"$job"}' ;;
  esac
done
"#).unwrap();
        gw.start_connector().unwrap();
        let until = |gw: &mut Gateway, condition: &dyn Fn(&Gateway) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !condition(gw) && Instant::now() < deadline {
                if let Ok(event) = rx.recv_timeout(Duration::from_millis(100)) {
                    gw.handle(event);
                }
            }
            assert!(condition(gw));
        };
        until(&mut gw, &|gw| gw.out.conn.ready);
        let add = "!jobs add 07:00 +08:00 Find news";
        let send = |gw: &mut Gateway, private| {
            gw.on_connector(In::Message { chat: "!room:test".into(), from: "@alice:test".into(), id: "$request".into(), text: add.into(), files: vec![], private, voice: false, verified_dm: false });
        };
        let store = Store::new(&gw.rt.paths).unwrap();
        send(&mut gw, false);
        assert!(store.list(None, jobs::now()).unwrap().contains("No scheduled jobs"));
        send(&mut gw, true);
        assert!(store.list(None, jobs::now()).unwrap().contains("Find news"));
        gw.job_command("!room:test", "@alice:test", true, "add 7am Find news");
        until(&mut gw, &|_| std::fs::read_to_string(state.join("got")).is_ok_and(|s|
            s.contains("Scheduled job #1") && s.contains("starting 20") && s.contains("Not scheduled")));
        let due = (jobs::now().div_euclid(86_400) + 2) * 86_400 - 3_600;

        let (url, requests) = crate::hooks::tests::model(vec![
            json!({"tool":"plugin","args":{"tool":"tavily/search","input":{"query":"news"}}}),
            json!("A digest with sources"),
        ]);
        gw.cfg.base_url = url;
        gw.cfg.model = "test".into();
        let (job, occurrence) = store.claim(due, due, "@bot:test", &gw.allow).unwrap().unwrap();
        gw.start_job(job, occurrence);
        until(&mut gw, &|_| store.list(None, due).unwrap().contains(" · sent · "));
        let calls = requests.try_iter().collect::<Vec<_>>();
        assert_eq!(calls[0].as_array().unwrap().len(), 2);
        assert!(!calls[0].to_string().contains("Private workspace instructions"));
        assert!(calls[1].to_string().contains("Example source"));
        assert!(gw.chats.is_empty(), "the job must not become a chat session");
        let wire = std::fs::read_to_string(state.join("got")).unwrap();
        let digest = wire.lines().find(|line| line.contains("A digest with sources")).unwrap();
        assert!(digest.contains(r#""type":"private_send""#) && digest.contains(r#""owner":"@alice:test""#) && digest.contains(r#""chat":"!room:test""#));

        // It finds more than there's room for: it writes the digest from that.
        std::fs::write(plugin.join("search"), "#!/bin/sh\nfor i in $(seq 1500); do echo \"Story $i \\\"quoted\\\" text\"; done\n").unwrap();
        crate::plugins::tests::approve_for_test(&gw.rt.paths.home, "tavily");
        let _ = gw.rt.plugins.refresh();
        let (url, requests) = crate::hooks::tests::model(vec![
            json!({"tool":"plugin","args":{"tool":"tavily/search","input":{"query":"news"}}}),
            json!("The digest of a lot"),
        ]);
        gw.cfg.base_url = url;
        gw.cfg.job_budget_tokens = 16_000;
        let occurrence = due + 86_400;
        let (job, _) = store.claim(occurrence, due, "@bot:test", &gw.allow).unwrap().unwrap();
        gw.start_job(job, occurrence);
        until(&mut gw, &|_| std::fs::read_to_string(state.join("got")).is_ok_and(|s| s.contains("The digest of a lot")));
        until(&mut gw, &|_| store.list(None, occurrence).unwrap().contains(" · sent · "));
        let asked = requests.try_iter().last().unwrap().to_string();
        assert!(asked.contains("write the digest now") && asked.contains("Story 1 ") && !asked.contains("Story 1500 "), "{}", asked.len());
        gw.cfg.job_budget_tokens = 150_000;
        let due = occurrence;

        let (url, _requests) = crate::hooks::tests::model(vec![json!({"tool":"write_file","args":{"path":"untouched","content":"fixture"}})]);
        gw.cfg.base_url = url;
        let (job, occurrence) = store.claim(due + 86_400, due, "@bot:test", &gw.allow).unwrap().unwrap();
        gw.start_job(job, occurrence);
        until(&mut gw, &|_| store.list(None, occurrence).unwrap().contains(" · failed · "));
        assert!(!gw.rt.paths.root.join("untouched").exists());
        let wire = std::fs::read_to_string(state.join("got")).unwrap();
        assert!(wire.lines().filter(|line| line.contains(r#""type":"send","req""#)).all(|l| l.contains("encrypted direct chat")));
        let dest = Destination { account: "@bot:test".into(), chat: "!room:test".into(), owner: "@alice:test".into() };
        gw.job_command(&dest.chat, &dest.owner, true, "cancel 1");
        assert!(!store.active(1).unwrap());

        // Asked in plain words, the agent sets a reminder. It's sent when it's due, once.
        use crate::reminders;
        let (url, requests) = crate::hooks::tests::model(vec![
            json!({"tool":"remind","args":{"action":"set","text":"Go to the bank","in_minutes":30}}),
            json!("It's set."),
        ]);
        gw.cfg.base_url = url;
        gw.on_connector(In::Message { chat: dest.chat.clone(), from: dest.owner.clone(), id: "$ask".into(), text: "remind me in half an hour to go to the bank".into(), files: vec![], private: true, voice: false, verified_dm: false });
        let got = || std::fs::read_to_string(state.join("got")).unwrap();
        until(&mut gw, &|_| got().contains("It's set."));
        assert!(requests.iter().nth(1).unwrap().to_string().contains("Set: reminder r1"));
        let paths = gw.rt.paths.clone();
        assert_eq!(reminders::list(&paths, Some(&dest)).unwrap().len(), 1);
        let now = jobs::now();
        reminders::add(&paths, dest.clone(), "Stand up", now + 1, None, now).unwrap();
        let due = Instant::now() + Duration::from_secs(12);
        while Instant::now() < due {
            if let Ok(event) = rx.recv_timeout(Duration::from_millis(100)) {
                gw.handle(event);
            }
            gw.tick();
        }
        let sent: Vec<String> = got().lines().filter(|l| l.contains("**Reminder:** Stand up")).map(String::from).collect();
        assert!(sent.len() == 1 && sent[0].contains(r#""type":"private_send""#) && sent[0].contains(r#""chat":"!room:test""#), "{sent:?}");
        assert_eq!(reminders::list(&paths, Some(&dest)).unwrap().len(), 1);
        // A new session says what it runs with.
        let news = jobs::Store::new(&paths).unwrap().add(dest.clone(), jobs::Daily::parse("20:00", "+08:00").unwrap(), "Find the news of the day", now).unwrap();
        gw.cfg.reasoning_effort = Some("xhigh".into());
        gw.chats.get_mut(&dest.chat).unwrap().conv.cfg.reasoning_effort = Some("xhigh".into());
        gw.command(&dest.chat, "new", "");
        until(&mut gw, &|_| got().contains("New session"));
        let new = got().lines().rev().find(|l| l.contains("New session")).unwrap().to_string();
        for part in ["🧠 Model: `test` · effort xhigh", "📏 Context: ", "compacts near ", "🗣️ Voice replies: not set up", &format!("⏰ Next job: #{news} Find the news of the day · "), "20:00", "1 reminder", &format!("📦 ezharness {}", env!("CARGO_PKG_VERSION"))] {
            assert!(new.contains(part), "{part}: {new}");
        }
        gw.job_command(&dest.chat, &dest.owner, true, &format!("cancel {news}"));
        gw.job_command(&dest.chat, &dest.owner, true, "cancel r1");
        assert!(reminders::list(&paths, None).unwrap().is_empty());
        // In a chat that others can read, it can't.
        gw.scheduler.heard(&dest.chat, &dest.owner, false);
        assert!(gw.scheduler.destination(&dest.chat).is_none());
        gw.shutdown(&rx);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn verified_private_context_is_detached_on_audience_change() {
        let (rt, _, base) = crate::tools::tests::test_rt("gateway-memory-scope");
        let (mut gw, _) = gateway(rt,&base.join("connector"));
        gw.account="@bot:test".into();
        assert!(gw.set_private("room","@owner:test",true));
        gw.ensure_chat("room");
        assert_eq!(gw.chats["room"].conv.meta.audience,memory::OWNER);
        assert!(gw.out.private.contains_key("room"));
        let private_id=gw.chats["room"].conv.meta.id.clone();
        gw.active=Some("room".into());
        assert!(!gw.set_private("room","@other:test",false));
        assert!(gw.chats["room"].conv.ctl.cancelled());
        gw.on_agent("room",Ev::Done{msgs:vec![],summary:String::new(),error:Some("cancelled".into()),rounds:0,took:Duration::ZERO,used:RunUsage::default()});
        assert!(gw.set_private("room","@other:test",false));
        gw.ensure_chat("room");
        assert_ne!(gw.chats["room"].conv.meta.id,private_id);
        assert_eq!(gw.chats["room"].conv.meta.audience,memory::room("@bot:test","room"));
        let _=std::fs::remove_dir_all(base);
    }

    #[test]
    #[cfg(unix)] // the stand-in connector is a sh script
    fn status_names_the_ezllm_gateway_and_the_effort_sent() {
        let (rt, _, base) = crate::tools::tests::test_rt("gateway-status-gw");
        let state = base.join("connector");
        let (mut gw, rx) = gateway(rt, &state);
        gw.start_connector().unwrap();
        while !gw.out.conn.ready {
            gw.handle(rx.recv_timeout(Duration::from_secs(10)).unwrap());
        }
        gw.ensure_chat("room");
        let status = |gw: &mut Gateway, n: usize| {
            gw.command("room", "status", "");
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let got = std::fs::read_to_string(state.join("got")).unwrap_or_default();
                if got.matches("Now:").count() == n || Instant::now() > deadline {
                    return got;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        let cfg = &mut gw.chats.get_mut("room").unwrap().conv.cfg;
        cfg.context = 200_000;
        cfg.compact_at = 90;
        let plain = status(&mut gw, 1);
        assert!(plain.contains("compacts near 175,000 tokens") && !plain.contains("summarizes at 90%"), "{plain}");
        assert!(plain.contains("Now:") && !plain.contains("ezllm"), "{plain}");
        gw.chats.get_mut("room").unwrap().conv.cfg = crate::llm::ezllm::learned("gateway-status", "medium");
        let got = status(&mut gw, 2);
        assert!(got.contains("Gateway: ezllm 2.7.0 · key my") && got.contains("effort **medium (sends low)**"), "{got}");
        gw.out.conn.shutdown();
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn full_access_is_only_for_the_private_chat() {
        let (rt, _, base) = crate::tools::tests::test_rt("gateway-full");
        let (mut gw, _) = gateway(rt, &base.join("connector"));
        gw.account = "@bot:test".into();
        gw.ensure_chat("shared");
        gw.command("shared", "permissions", "full yes");
        assert!(!gw.chats["shared"].conv.ctl.full_on());
        assert!(gw.set_private("room", "@owner:test", true));
        gw.ensure_chat("room");
        gw.command("room", "permissions", "full");
        assert!(!gw.chats["room"].conv.ctl.full_on(), "the warning comes first");
        gw.command("room", "permissions", "full yes");
        assert!(gw.chats["room"].conv.ctl.full_access());
        // Someone else is there now: a new conversation, without it.
        assert!(gw.set_private("room", "@other:test", false));
        gw.ensure_chat("room");
        assert!(!gw.chats["room"].conv.ctl.full_on());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_private_chat_is_known_again_after_a_restart() {
        let (rt, _, base) = crate::tools::tests::test_rt("gateway-private-again");
        let (mut gw, _) = gateway(rt, &base.join("connector"));
        gw.account = "@bot:test".into();
        gw.native_matrix = true;
        let link = gw.rt.paths.home.join("memory-matrix-owner.json");
        std::fs::write(&link, r#"["@bot:test","@owner:test"]"#).unwrap();
        let key = "dm:@bot:test/@owner:test/!room:test";
        gw.sessions.insert(key.into(), "s1".into());
        gw.sessions.insert("!room:test".into(), "s0".into());
        gw.sessions.insert("!other:test".into(), "s2".into());
        assert_eq!(gw.chat_of(key), None, "a connector that can't make sure that it's private");
        gw.out.owner_only = true;
        assert_eq!(gw.known_chats().into_iter().collect::<Vec<_>>(), ["!other:test", "!room:test"]);
        assert_eq!((gw.route("!room:test").as_str(), gw.route("!other:test").as_str()), (key, "!other:test"));
        // Not one that others are in now, or after the link is gone.
        gw.out.private.clear();
        gw.ensure_chat("!room:test");
        assert_eq!((gw.chat_of(key).as_deref(), gw.out.private.len()), (Some("!room:test"), 0));
        gw.chats.clear();
        std::fs::remove_file(link).unwrap();
        assert_eq!((gw.chat_of(key), gw.out.private.len()), (None, 0));
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(unix)] // the stand-in connector is a sh script
    #[test]
    fn it_says_when_it_restarts() {
        let (rt, _, base) = crate::tools::tests::test_rt("gateway-restart");
        let state = base.join("connector");
        let restarting = rt.paths.sessions().join("restarting");
        let (mut gw, rx) = gateway(rt, &state);
        gw.sessions.insert("room".into(), "s1".into());
        // Start it and stop it again. What it says while it runs, and as it goes.
        let mut run = || {
            let _ = std::fs::remove_file(state.join("got"));
            gw.start_connector().unwrap();
            while !gw.out.conn.ready {
                gw.handle(rx.recv_timeout(Duration::from_secs(10)).unwrap());
            }
            gw.shutdown(&rx); // waits for the connector to end
            let got = std::fs::read_to_string(state.join("got")).unwrap();
            ["You can continue", "I'm restarting"].map(|s| got.lines().filter(|l| l.contains(s) && l.contains(r#""chat":"room""#)).count())
        };
        assert_eq!(run(), [0, 1], "it starts for the first time");
        assert_eq!(run(), [1, 1]);
        // After a crash it can't know whether it's the first of many.
        std::fs::remove_file(&restarting).unwrap();
        assert_eq!(run(), [0, 1]);
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(unix)]
    #[test]
    fn files_reach_the_chat() {
        let (rt, _, base) = crate::tools::tests::test_rt("gateway-files");
        let state = base.join("connector");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("outgoing-99"), "left over").unwrap();
        // A link that a connector could leave where the next copy goes.
        let mine = base.join("mine");
        std::fs::write(&mine, "mine").unwrap();
        let (mut gw, rx) = gateway(rt, &state);
        let file = |name: &str| {
            let (reply, answer) = mpsc::channel();
            (Ev::File(Outgoing { name: name.into(), mime: "text/plain", data: b"hello".to_vec(), reply }), answer)
        };
        // Handle what comes in until the answer does.
        let pump = |gw: &mut Gateway, answer: &Receiver<Result<(), String>>| loop {
            if let Ok(a) = answer.try_recv() {
                break a;
            }
            gw.handle(rx.recv_timeout(Duration::from_secs(10)).expect("an answer"));
        };
        gw.start_connector().unwrap();
        gw.ensure_chat("early");
        gw.chats.get_mut("early").unwrap().view = Some(TurnView::new(false));
        let (ev, answer) = file("a.txt");
        gw.on_agent("early", ev);
        assert!(answer.recv().unwrap().unwrap_err().contains("down at the moment"), "it isn't ready yet");
        assert!(!gw.chats["early"].conv.cfg.sends_files);
        while !gw.out.conn.ready {
            gw.handle(rx.recv_timeout(Duration::from_secs(10)).unwrap());
        }
        gw.ensure_chat("room");
        assert!(gw.chats["room"].conv.cfg.sends_files);
        gw.chats.get_mut("room").unwrap().view = Some(TurnView::new(false));
        let next = gw.out.conn.next_req() + 1;
        std::os::unix::fs::symlink(&mine, state.join(format!("outgoing-{next}"))).unwrap();

        for (name, how) in [("a.txt", Ok(())), ("no", Err("too large")), ("crash", Err("broke off"))] {
            let (ev, answer) = file(name);
            gw.on_agent("room", ev);
            match (pump(&mut gw, &answer), how) {
                (Ok(()), Ok(())) => {}
                (Err(e), Err(part)) => assert!(e.contains(part), "{name}: {e}"),
                (got, _) => panic!("{name}: {got:?}"),
            }
        }
        let got = std::fs::read_to_string(state.join("got")).unwrap();
        assert!(got.contains(r#""chat":"room""#) && got.contains(r#""name":"a.txt","mime":"text/plain""#), "{got}");
        assert_eq!(std::fs::read_to_string(state.join("arrived")).unwrap(), "hello");
        assert_eq!(std::fs::read_to_string(&mine).unwrap(), "mine");
        assert!(gw.out.waiting_for.is_empty());
        let left: Vec<_> = std::fs::read_dir(&state).unwrap().flatten().map(|f| f.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with(OUTGOING)).collect();
        assert!(left.is_empty(), "{left:?}");
        gw.out.conn.shutdown();
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    #[cfg(unix)] // the stand-in connector is a sh script
    fn the_card_follows_the_users_message() {
        let (rt, _, base) = crate::tools::tests::test_rt("gateway-card-below");
        let state = base.join("connector");
        let (mut gw, rx) = gateway(rt, &state);
        gw.start_connector().unwrap();
        while !gw.out.conn.ready {
            gw.handle(rx.recv_timeout(Duration::from_secs(10)).unwrap());
        }
        gw.ensure_chat("room");
        gw.active = Some("room".into());
        let mut v = TurnView::new(false);
        v.steps.push(Step::Tool { id: "1".into(), verb: "Shell".into(), detail: "make probe".into(), depth: 0, state: StepState::Running, summary: String::new() });
        v.running.insert("1".into(), Instant::now());
        v.progress = Progress::Sent(Card { account: gw.account.clone(), chat: "room".into(), owner: None, id: "$card1".into() });
        gw.chats.get_mut("room").unwrap().view = Some(v);
        let progress = |gw: &Gateway| match &gw.chats["room"].view.as_ref().unwrap().progress {
            Progress::NotSent => "not sent",
            Progress::Sending(_) => "sending",
            Progress::Sent(_) => "sent",
            Progress::Failed => "failed",
        };

        gw.dispatch_prompt("room".into(), "$m1".into(), "Also check the logs".into());
        assert_eq!(progress(&gw), "not sent", "the old card is done with");
        gw.tick();
        assert_eq!(progress(&gw), "sending", "a new one goes below the message");
        // Mid-turn the saved history is stale: the model's own count is live.
        gw.on_agent("room", Ev::Usage { last_prompt: 150_000, used: RunUsage::default() });
        gw.chats["room"].conv.ctl.always.lock().unwrap().insert("shell:cargo".into());
        gw.command("room", "status", "");
        let got = || std::fs::read_to_string(state.join("got")).unwrap_or_default();
        let deadline = Instant::now() + Duration::from_secs(10);
        // `sh`'s echo turns `\n` into line breaks: look at the text as a whole.
        while !got().contains("effort **") && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let got = got();
        let at = |has: &str| got.find(has).unwrap_or_else(|| panic!("no {has}: {got}"));
        let (seen, moved, card, status) = (at(r#""type":"react""#), at("⤵️ **Continued below**"), at("⚡ **Working**"), at("effort **"));
        assert!(seen < moved && moved < card && card < status, "{got}");
        assert!(got[..moved].rfind(r#""type":"edit""#) > Some(seen) && got[seen..moved].contains(r#""id":"$card1""#), "{got}");
        assert!(got[card..status].contains("make probe") && !got[card..].contains(r#""type":"edit""#), "{got}");
        let status = &got[at("Now:")..];
        let cfg = &gw.chats["room"].conv.cfg;
        let context = format!("Context: {} **{}%** · ~150,000 of {} tokens · compacts near {} tokens", render::bar(150_000, cfg.context as u64), 150_000 * 100 / cfg.context, render::grouped(cfg.context as u64), render::grouped(crate::llm::Limits::of(cfg).compact_tokens as u64));
        assert!(got.contains(&context), "{context}: {got}");
        assert!(got.contains("Access: sandboxed · approved for this session: `cargo` commands"), "{got}");
        assert!(got.contains("Access: sandboxed"), "status says whether full access is on: {got}");
        assert!(got.contains("effort **the model's own**") && status.contains("working for 0:0") && status.contains("1 action · now running `make probe`"), "{status}");

        // With nothing new, the card's clock still moves once a minute.
        let v = gw.chats.get_mut("room").unwrap().view.as_mut().unwrap();
        v.progress = Progress::Sent(Card { account: String::new(), chat: "room".into(), owner: None, id: "$card2".into() });
        v.dirty = false;
        gw.tick();
        let v = gw.chats.get_mut("room").unwrap().view.as_mut().unwrap();
        v.last_edit = Instant::now() - HEARTBEAT;
        gw.tick();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !std::fs::read_to_string(state.join("got")).unwrap_or_default().contains(r#""id":"$card2""#) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let edits = std::fs::read_to_string(state.join("got")).unwrap().matches(r#""id":"$card2""#).count();
        assert_eq!(edits, 1, "once, after a minute");
        gw.shutdown(&rx);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn jobs_run_alongside_chat() {
        let (rt, _, base) = crate::tools::tests::test_rt("gateway-job-alongside");
        let (mut gw, _rx) = gateway(rt, &base.join("connector"));
        let (url, _) = crate::hooks::tests::model(vec![serde_json::json!("Hello."), serde_json::json!("Hi.")]);
        (gw.cfg.base_url, gw.cfg.model) = (url, "test".into());
        let job = gw.scheduler.pretend_running();
        gw.ensure_chat("room");
        gw.dispatch_prompt("room".into(), "$m1".into(), "Hello".into());
        assert_eq!(gw.active.as_deref(), Some("room"), "the chat doesn't wait for the job");
        assert!(gw.queue.is_empty() && !job.cancelled(), "and doesn't stop it");
        // Another chat waits for this one, also when the job ends first.
        gw.ensure_chat("other");
        gw.dispatch_prompt("other".into(), "$m2".into(), "Hi".into());
        gw.next_in_queue();
        assert_eq!((gw.active.as_deref(), gw.queue.len()), (Some("room"), 1));
        if let Some(c) = gw.chats.get("room") {
            c.conv.ctl.cancel.store(true, Ordering::SeqCst);
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    #[cfg(unix)] // the stand-in connector is a sh script
    fn retry_sends_the_last_message_again() {
        use std::io::Write;
        let (rt, _, base) = crate::tools::tests::test_rt("gateway-retry");
        let state = base.join("connector");
        let (mut gw, rx) = gateway(rt, &state);
        gw.start_connector().unwrap();
        while !gw.out.conn.ready {
            gw.handle(rx.recv_timeout(Duration::from_secs(10)).unwrap());
        }
        // Its first answer is an error.
        let (asked, requests) = mpsc::channel();
        let asked = std::sync::Mutex::new(asked);
        let served = std::sync::atomic::AtomicUsize::new(0);
        gw.cfg.base_url = crate::llm::tests::server(move |mut s, request| {
            let body = request.split_once("\r\n\r\n").unwrap().1;
            let sent: Value = serde_json::from_str(body).unwrap();
            lock(&asked).send(sent["messages"].as_array().unwrap().iter().rfind(|m| m["role"] == "user").unwrap()["content"].as_str().unwrap().to_string()).unwrap();
            let (status, body) = if served.fetch_add(1, Ordering::SeqCst) == 0 {
                ("400 Bad Request", r#"{"error":{"message":"the model fell over"}}"#.to_string())
            } else {
                ("200 OK", "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Seven.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_string())
            };
            let _ = write!(s, "HTTP/1.1 {status}\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        });
        gw.cfg.model = "test".into();
        gw.ensure_chat("room");
        gw.command("room", "retry", "");
        assert!(gw.active.is_none() && requests.try_recv().is_err(), "nothing to try again yet");

        let finish = |gw: &mut Gateway| {
            while gw.active.is_some() {
                gw.handle(rx.recv_timeout(Duration::from_secs(20)).unwrap());
            }
        };
        let said = |gw: &Gateway| lock(&gw.chats["room"].conv.ctl.original_text).clone();
        gw.origins.insert("$m".into(), ("@me:x".into(), "$m".into(), "How many balloons?".into(), false));
        gw.dispatch_prompt("room".into(), "$m".into(), "How many balloons?".into());
        gw.command("room", "retry", "");
        finish(&mut gw);
        assert!(requests.recv().unwrap().starts_with("How many balloons?"));
        assert!(requests.try_recv().is_err(), "not while it works on it");

        gw.command("room", "retry", "");
        assert_eq!(said(&gw), None, "the turn took it");
        assert_eq!(gw.chats["room"].last.as_ref().unwrap().typed.as_deref(), Some("How many balloons?"), "the user's own words");
        finish(&mut gw);
        let again = requests.recv().unwrap();
        assert!(again.starts_with("How many balloons?") && again.contains("ended early with an error") && again.contains("the model fell over"), "{again}");

        // After an answer too, with more words.
        gw.command("room", "retry", "Count the red ones.");
        finish(&mut gw);
        let again = requests.recv().unwrap();
        assert!(again.starts_with("How many balloons?\n\nCount the red ones.") && again.contains("they want another try") && !again.contains("fell over"), "{again}");

        // Another session has nothing to do with it.
        gw.command("room", "new", "");
        gw.command("room", "retry", "");
        assert!(gw.active.is_none() && requests.try_recv().is_err());
        let deadline = Instant::now() + Duration::from_secs(10);
        let got = || std::fs::read_to_string(state.join("got")).unwrap_or_default();
        while got().matches("no message to try again").count() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let got = got();
        assert!(got.matches("no message to try again").count() == 2 && got.contains("Send `!retry` to try again") && got.contains("still working on it"), "{got}");
        gw.shutdown(&rx);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    #[cfg(unix)] // the stand-in connector is a sh script
    fn a_long_task_says_how_it_is_going() {
        let (rt, _, base) = crate::tools::tests::test_rt("gateway-milestones");
        let state = base.join("connector");
        let (mut gw, rx) = gateway(rt, &state);
        gw.start_connector().unwrap();
        while !gw.out.conn.ready {
            gw.handle(rx.recv_timeout(Duration::from_secs(10)).unwrap());
        }
        gw.ensure_chat("room");
        gw.active = Some("room".into());
        let todo = |content: &str, status| Todo { content: content.into(), status };
        let plan = |first, second| Ev::Todos(vec![todo("Build the probe", first), todo("Run it", second)]);
        for (tag, ago) in [("short", 60), ("long", 660)] {
            let mut v = TurnView::new(false);
            v.started = Instant::now() - Duration::from_secs(ago);
            v.steps.push(Step::Tool { id: "1".into(), verb: "Shell".into(), detail: "make".into(), depth: 0, state: StepState::Ok, summary: String::new() });
            v.progress = Progress::Sent(Card { account: String::new(), chat: "room".into(), owner: None, id: format!("${tag}") });
            gw.chats.get_mut("room").unwrap().view = Some(v);
            gw.on_agent("room", plan(TodoStatus::InProgress, TodoStatus::Pending));
            gw.on_agent("room", plan(TodoStatus::Done, TodoStatus::InProgress));
            gw.on_agent("room", plan(TodoStatus::Done, TodoStatus::InProgress));
        }
        let got = || std::fs::read_to_string(state.join("got")).unwrap_or_default();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !got().contains("$long") && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let got = got();
        assert_eq!(got.matches(r#""text":"☑️ Build the probe"#).count(), 1, "once, and only on the long task: {got}");
        let (said, moved) = (got.find(r#""text":"☑️ Build the probe"#).unwrap(), got.find(r#""id":"$long""#).unwrap());
        assert!(got[said..moved].contains("🔸 Next: Run it · 1 of 2 done · 11:0") && !got.contains("$short"), "{got}");
        let message = &got[got[..said].rfind('{').unwrap()..moved];
        assert!(message.starts_with(r#"{"type":"send""#) && !message.contains("notice"), "a message that notifies: {got}");
        gw.shutdown(&rx);
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(unix)] // The stand-in connector is a shell script.
    #[test]
    fn only_the_last_report_is_sent() {
        let (rt, _, base) = crate::tools::tests::test_rt("gateway-last-report");
        let state = base.join("connector");
        let (mut gw, rx) = gateway(rt, &state);
        gw.start_connector().unwrap();
        while !gw.out.conn.ready {
            gw.handle(rx.recv_timeout(Duration::from_secs(10)).unwrap());
        }
        gw.ensure_chat("room");
        for (n, again, error) in [(1, "Second report 1.", None), (2, "", Some("HTTP 502: Bad Gateway")), (3, "Second rep", Some("cancelled")), (4, "", None)] {
            gw.active = Some("room".into());
            gw.chats.get_mut("room").unwrap().view = Some(TurnView::new(false));
            gw.on_agent("room", Ev::Delta(format!("First report {n}.")));
            gw.on_agent("room", Ev::GoingOn { answer: format!("First report {n}.") });
            gw.on_agent("room", Ev::Delta(again.into()));
            gw.on_agent("room", Ev::Done { msgs: vec![], summary: String::new(), error: error.map(String::from), rounds: 2, took: Duration::ZERO, used: RunUsage::default() });
        }
        gw.out.say("room", "the end", false);
        let got = || std::fs::read_to_string(state.join("got")).unwrap_or_default();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !got().contains("the end") && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let got = got();
        let sent = |text: &str| got.matches(&format!(r#""text":"{text}""#)).count();
        assert_eq!((sent("Second report 1."), got.matches("First report 1").count()), (1, 0), "the new report, alone: {got}");
        assert_eq!((sent("First report 2."), sent("First report 3."), sent("First report 4.")), (1, 1, 1), "no new report: the one from before isn't lost: {got}");
        assert!(!got.contains("Second rep\""), "half a report: {got}");
        gw.shutdown(&rx);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn steps_setting() {
        assert_eq!(StepsView::parse(""), StepsView::Card);
        assert_eq!(StepsView::parse(" Thread "), StepsView::Thread);
        assert_eq!(StepsView::parse("bogus"), StepsView::Card);
    }

    #[test]
    fn the_answer_comes_with_the_checks() {
        let said = |s: &str| Step::Said(s.into());
        let mut steps = vec![said("Looking."), Step::Note("x".into()), said("Done."), Step::Note("check".into())];
        assert_eq!(with_report(&mut steps, "Done.", "✅ passed"), "Done.\n\n✅ passed");
        assert_eq!(steps, vec![said("Looking."), Step::Note("x".into()), Step::Note("check".into())]);
        assert_eq!(with_report(&mut steps, "Other.", "✅"), "Other.\n\n✅");
        assert_eq!(steps.len(), 3);
    }

    #[test]
    fn progress_edits_slow_down_on_long_tasks() {
        assert_eq!(edit_interval(Duration::from_secs(5)), Duration::from_secs(3));
        assert_eq!(edit_interval(Duration::from_secs(120)), Duration::from_secs(12));
        assert_eq!(edit_interval(Duration::from_secs(3600)), Duration::from_secs(30));
    }

    #[test]
    fn allowlist_and_ids() {
        assert_eq!(parse_allow(" @a:x.org, @b:y\n@a:x.org "), vec!["@a:x.org".to_string(), "@b:y".to_string()]);
        assert!(valid_user_id("@you:example.org"));
        assert!(!valid_user_id("you:example.org"));
        assert!(!valid_user_id("@you"));
        assert!(!valid_user_id("@y ou:x"));
    }

    #[test]
    fn file_names_are_made_safe() {
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name(".bashrc"), "bashrc");
        assert_eq!(safe_file_name("my photo (1).png"), "my_photo__1_.png");
        assert_eq!(safe_file_name(""), "file");
        assert_eq!(human_size(2048), "2 KB");
    }

    #[cfg(unix)]
    #[test]
    fn every_file_that_was_sent_is_kept() {
        let (rt, _, base) = crate::tools::tests::test_rt("gateway-inbox");
        let state = base.join("connector");
        let (gw, _rx) = gateway(rt, &state);
        let inbox = state.join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        let sent = |n: usize, name: &str| {
            let path = inbox.join(format!("{n}"));
            std::fs::write(&path, format!("file {n}")).unwrap();
            proto::File { path: path.display().to_string(), name: name.into(), mime: "image/jpeg".into() }
        };
        // What a command could leave in the scratchpad: a link that leads out.
        let (scratch, outside) = (gw.rt.paths.scratch(), base.join("outside"));
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, scratch.join("inbox")).unwrap();
        let long = format!("{}.pdf", "é".repeat(200));
        let notes = gw.take_files(&[sent(1, "photo.jpg"), sent(2, "photo.jpg"), sent(3, "photo.jpg"), sent(4, &long)]);
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "nothing follows the link");
        let mut kept: Vec<(String, String)> = std::fs::read_dir(scratch.join("inbox")).unwrap().flatten().map(|e| (std::fs::read_to_string(e.path()).unwrap(), e.file_name().into_string().unwrap())).collect();
        kept.sort();
        assert_eq!(kept.iter().map(|k| k.0.as_str()).collect::<Vec<_>>(), ["file 1", "file 2", "file 3", "file 4"], "{notes:?}");
        assert!(kept[3].1.ends_with(".pdf"), "{}", kept[3].1);
        assert_eq!(notes.len(), 4);
        // One that can't be taken isn't passed over in silence.
        let notes = gw.take_files(&[proto::File { path: "/etc/hostname".into(), name: "x.txt".into(), mime: String::new() }]);
        assert!(notes.len() == 1 && notes[0].contains("x.txt") && notes[0].contains("couldn't"), "{notes:?}");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn admin_needs_typed_input() {
        let (rt, _, base) = crate::tools::tests::test_rt("gateway-admin");
        let (mut gw, _rx) = gateway(rt, &base.join("connector"));
        gw.ensure_chat("!a");
        let (reply, answer) = mpsc::channel();
        gw.chats.get_mut("!a").unwrap().waiting = Some(Waiting::Approval {
            reply, admin: true, always: true, turn: false, req: 1, msg: None,
        });
        gw.answer("!a", "y", None);
        for (id, text, voice) in [("one","a",true),("two","s",false),("three","a",false)] {
            assert!(answer.try_recv().is_err());
            gw.origins.insert(id.into(), ("owner".into(), id.into(), text.into(), voice));
            gw.answer("!a",text,Some(id));
        }
        assert_eq!(answer.try_recv().unwrap(), Decision::Always);

        // A reaction can decline, but not approve.
        let (reply, answer) = mpsc::channel();
        gw.allow = vec!["@me:x".into()];
        gw.chats.get_mut("!a").unwrap().waiting = Some(Waiting::Approval {
            reply, admin: true, always: true, turn: false, req: 2, msg: Some("$ask".into()),
        });
        gw.on_reaction("!a", "@me:x", "$ask", "👍", true);
        assert!(answer.try_recv().is_err());
        gw.on_reaction("!a", "@me:x", "$ask", "❌", false);
        assert_eq!(answer.try_recv().unwrap(), Decision::No(None));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_tap_counts_for_the_approval_it_is_on() {
        let (rt, _, base) = crate::tools::tests::test_rt("gateway-tap");
        let (mut gw, _rx) = gateway(rt, &base.join("connector"));
        gw.ensure_chat("!a");
        gw.active = Some("!a".into());
        gw.chats.get_mut("!a").unwrap().view = Some(TurnView::new(false));
        let ask = |gw: &mut Gateway| {
            let (reply, answer) = mpsc::channel();
            let before: Vec<u64> = gw.out.waiting_for.keys().copied().collect();
            gw.on_agent("!a", Ev::Ask(crate::llm::Approval { title: "Run?".into(), body: "x".into(), reason: String::new(), diff: vec![], always: None, turn: None, reply }));
            (gw.out.waiting_for.keys().copied().find(|k| !before.contains(k)).unwrap(), answer)
        };
        let (first, _a) = ask(&mut gw);
        gw.answer("!a", "n", None);
        let (second, _b) = ask(&mut gw);
        // The first one's id comes late: it isn't the second one's.
        gw.on_sent(first, "$first".into());
        let on = |gw: &Gateway| match &gw.chats["!a"].waiting { Some(Waiting::Approval { msg, .. }) => msg.clone(), _ => panic!("nothing waits") };
        assert_eq!(on(&gw), None);
        gw.on_sent(second, "$second".into());
        assert_eq!(on(&gw).as_deref(), Some("$second"));
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(unix)]
    #[test]
    fn a_connector_that_only_closes_its_output_is_stopped() {
        let (rt, _, base) = crate::tools::tests::test_rt("gateway-closed");
        let state = base.join("connector");
        let (mut gw, rx) = gateway(rt, &state);
        std::fs::write(state.join("serve"), "exec >&-\nexec sleep 30\n").unwrap();
        gw.start_connector().unwrap();
        let input = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let start = Instant::now();
        gw.handle(input);
        assert!(start.elapsed() < Duration::from_secs(10), "the gateway waited for it: {:?}", start.elapsed());
        assert!(!gw.out.conn.ready);
        let _ = std::fs::remove_dir_all(base);
    }
}
