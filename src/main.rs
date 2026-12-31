//! ezharness — a terminal agent harness with a soul, memory and skills,
//! jailed to one workspace folder.
mod checker;
mod commands;
mod config;
mod conv;
mod diff;
mod doctor;
mod gateway;
mod git;
mod hooks;
#[cfg(target_os = "linux")]
mod host_job;
mod jobs;
mod reminders;
mod journal;
mod llm;
mod mcp;
mod memory;
mod native_memory;
mod os;
mod paths;
mod pictures;
mod providers;
mod plugins;
mod prompt;
mod rt;
mod sandbox;
mod session;
mod shell;
mod skills;
mod soul;
mod tell;
mod tools;
mod ui;
mod verify;
mod voice;
mod wall;
mod web;
mod web_ui;

use crate::os::Real;
use config::{Mode, SandboxPref};
use llm::{Decision, Ev};
use rt::Runtime;
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Args {
    print: bool,
    workspace: Option<PathBuf>,
    model: Option<String>,
    mode: Option<Mode>,
    cont: bool,
    resume: Option<Option<String>>,
    sandbox: Option<SandboxPref>,
    yes: bool,
    full: bool,
    no_mouse: bool,
    gateway: bool,
    web_ui: bool,
    listen: Option<std::net::SocketAddr>,
    public_origin: Option<web_ui::PublicOrigin>,
    connector: Option<PathBuf>,
    plugins: Option<Vec<String>>,
    voice: bool,
    doctor: Option<bool>,
    doctor_check_model: bool,
    memory: Option<Vec<String>>,
    sessions: bool,
    jobs: Option<String>,
    tell: Option<tell::Call>,
    prompt: Vec<String>,
}

const USAGE: &str = "\
USAGE
  ezharness [options] [prompt…]
  ezharness web [-C DIR] [--listen ADDR] [--public-origin HTTPS-ORIGIN]
                               serve the browser interface locally or behind a proxy
  ezharness gateway [options]  serve the agent over Matrix (see the README)
  ezharness [-C DIR] sessions  list past sessions in this workspace
  ezharness [-C DIR] jobs [history | pause | resume | cancel ID]
                               the bot's reminders and scheduled jobs
  ezharness send FILE [\"NOTE\"]
                               for programs: send the bot's owner a file in chat
  ezharness tell [--wait] \"MESSAGE\"
                               for programs: give the bot a task (tell --help)
  ezharness plugins [list | new NAME | add NAME-FOLDER-OR-URL [NAME] |
                     mcp NAME URL-OR-COMMAND… | enable NAME | disable NAME]
  ezharness voice              choose an app for voice notes, or turn them off
  ezharness [-C DIR] doctor [--json] [--check-model]
                               check setup
  ezharness [-C DIR] memory COMMAND
                               inspect and maintain local memory (memory --help)

OPTIONS
  -p, --print            run one prompt without the UI, print the reply, exit
  -C, --workspace DIR    the folder the agent is confined to (default: current folder)
  -m, --model NAME       model to use (default: EZHARNESS_MODEL)
      --mode MODE        auto | ask | plan (default: auto, and ask with web)
  -c, --continue         resume the most recent session in this workspace
  -r, --resume [ID]      resume a session by id, prefix or number (no id: pick one)
      --sandbox KIND     auto | bwrap | landlock | off (default: auto)
      --yes              with --print: approve everything that would ask (alias --approve-all)
      --full-access      no sandbox, approvals, safety check or workspace limits
      --no-mouse         don't capture the mouse (keeps native text selection)
      --listen ADDR      web: address for other devices, like 0.0.0.0:8765
      --public-origin URL
                         web: HTTPS origin served by a reverse proxy
      --connector PATH   gateway: the connector program, or plugin:NAME
                         (default: ezharness-matrix)
  -h, --help             this help
  -V, --version          print the version

Config comes from the environment, a .env file (workspace, then ~/.ezharness/.env)
or ~/.ezharness/config.toml.
Run with no model configured to see the setup guide.";

/// The first words that aren't a prompt.
const SUBCOMMANDS: &[&str] = &["web", "gateway", "sessions", "jobs", "send", "tell", "plugins", "voice", "doctor", "memory", "help"];

fn usage() -> String {
    format!("ezharness {} — a terminal agent with a soul, memory and skills, jailed to one folder\n\n{USAGE}", env!("CARGO_PKG_VERSION"))
}

/// Markdown for a terminal that shows it as it is.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            '`' => {}
            c => out.push(c),
        }
    }
    out
}

fn list_sessions(paths: &paths::Paths) -> String {
    let all = session::list(paths);
    if all.is_empty() {
        return "No past sessions in this workspace.".into();
    }
    let mut out = String::new();
    for (i, m) in all.iter().take(20).enumerate() {
        let title: String = session::clip(&m.title, 60).chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        out += &format!("{:>3}  {}  {title}\n     {} · {}\n", i + 1, m.id, session::ago(m.updated), gateway::plural(m.turns, "turn"));
    }
    if all.len() > 20 {
        out += &format!("…and {} older\n", all.len() - 20);
    }
    out + "\nGo on with one: ezharness -r NUMBER-OR-ID"
}

/// `0.0.0.0:8765`, `[::]:8765`, or an address alone, which gets port 8765.
fn listen_address(v: &str) -> Result<std::net::SocketAddr, String> {
    v.parse()
        .or_else(|_| v.trim_matches(['[', ']']).parse::<std::net::IpAddr>().map(|ip| (ip, 8765).into()))
        .map_err(|_| format!("--listen needs an address like 0.0.0.0:8765, not `{v}`"))
}

fn parse_args(mut raw: Vec<String>) -> Result<Args, String> {
    let mut a = Args::default();
    if raw.first().is_some_and(|a| a == "gateway") {
        raw.remove(0);
        a.gateway = true;
    } else if raw.first().is_some_and(|a| a == "web") {
        raw.remove(0);
        a.web_ui = true;
    } else if raw.first().is_some_and(|a| a == "plugins") && !raw.iter().any(|a| matches!(a.as_str(), "-h" | "--help")) {
        raw.remove(0);
        a.plugins = Some(raw);
        return Ok(a);
    } else if raw.first().is_some_and(|a| a == "memory") {
        raw.remove(0);
        a.memory = Some(raw);
        return Ok(a);
    } else if raw == ["voice"] {
        a.voice = true;
        return Ok(a);
    }
    let raw = raw;
    let mut i = 0;
    let mut rest_is_prompt = false;
    let value = |i: &mut usize, name: &str, inline: Option<String>| -> Result<String, String> {
        if let Some(v) = inline {
            return Ok(v);
        }
        *i += 1;
        raw.get(*i).cloned().ok_or_else(|| format!("{name} needs a value"))
    };
    while i < raw.len() {
        let arg = raw[i].clone();
        if !rest_is_prompt && !a.gateway && !a.web_ui && !a.print && a.prompt.is_empty() && arg == "doctor" {
            let usage = "usage: ezharness [-C DIR] [-m MODEL] [--sandbox KIND] [--connector PATH] doctor [--json] [--check-model]";
            a.doctor = Some(false);
            for flag in &raw[i + 1..] {
                match flag.as_str() {
                    "--json" if a.doctor == Some(false) => a.doctor = Some(true),
                    "--check-model" if !a.doctor_check_model => a.doctor_check_model = true,
                    "-h" | "--help" => {
                        println!("{usage}");
                        std::process::exit(0);
                    }
                    _ => return Err(usage.into()),
                }
            }
            return Ok(a);
        }
        if !rest_is_prompt && !a.gateway && !a.web_ui && !a.print && a.prompt.is_empty() && arg == "memory" {
            a.memory = Some(raw[i+1..].to_vec());
            return Ok(a);
        }
        if !rest_is_prompt && !a.gateway && !a.web_ui && !a.print && a.prompt.is_empty() {
            // More words than these take make it a prompt, like "jobs are failing, why?"
            match (arg.as_str(), &raw[i + 1..]) {
                ("help", []) => {
                    println!("{}", usage());
                    std::process::exit(0);
                }
                ("send" | "tell", rest) => {
                    a.tell = Some(tell::parse(&arg, rest)?);
                    return Ok(a);
                }
                ("sessions", []) => {
                    a.sessions = true;
                    return Ok(a);
                }
                ("jobs", rest) if rest.is_empty() || rest.len() <= 2 && ["list", "history", "pause", "resume", "cancel", "delete", "remove", "run", "move"].contains(&rest[0].as_str()) => {
                    a.jobs = Some(rest.join(" "));
                    return Ok(a);
                }
                (word, []) if !word.starts_with('-') => if let Some(meant) = ui::meant(word, SUBCOMMANDS.iter().copied()) {
                    return Err(format!("no command `{word}`. Did you mean `{meant}`? To send it as a prompt: ezharness -- {word}"));
                },
                _ => {}
            }
        }
        if rest_is_prompt || !arg.starts_with('-') || arg == "-" {
            a.prompt.push(arg);
            i += 1;
            continue;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        // `--full-access=false` must not turn it on.
        if inline.is_some() && matches!(flag.as_str(), "--print" | "--continue" | "--yes" | "--approve-all" | "--full-access" | "--no-mouse" | "--help" | "--version") {
            return Err(format!("{flag} doesn't take a value"));
        }
        match flag.as_str() {
            "--" => rest_is_prompt = true,
            "-p" | "--print" => a.print = true,
            "-C" | "--workspace" | "--cwd" => a.workspace = Some(PathBuf::from(value(&mut i, &flag, inline)?)),
            "-m" | "--model" => a.model = Some(value(&mut i, &flag, inline)?),
            "--mode" => {
                let v = value(&mut i, &flag, inline)?;
                a.mode = Some(Mode::parse(&v).ok_or_else(|| format!("unknown mode `{v}` (auto, ask, plan)"))?);
            }
            "-c" | "--continue" => a.cont = true,
            "-r" | "--resume" => {
                a.resume = Some(inline.or_else(|| {
                    let next = raw.get(i + 1).filter(|n| !n.starts_with('-'))?;
                    i += 1;
                    Some(next.clone())
                }));
            }
            "--sandbox" => {
                let v = value(&mut i, &flag, inline)?;
                a.sandbox = Some(SandboxPref::parse(&v).ok_or_else(|| format!("unknown sandbox `{v}` (auto, bwrap, landlock, off)"))?);
            }
            "--yes" | "--approve-all" | "-y" => a.yes = true,
            "--full-access" => a.full = true,
            "--no-mouse" => a.no_mouse = true,
            "--listen" => a.listen = Some(listen_address(&value(&mut i, &flag, inline)?)?),
            "--public-origin" if a.web_ui => {
                a.public_origin = Some(web_ui::PublicOrigin::parse(&value(&mut i, &flag, inline)?)?);
            }
            "--public-origin" => return Err("--public-origin works only with `ezharness web`".into()),
            "--connector" => a.connector = Some(PathBuf::from(value(&mut i, &flag, inline)?)),
            "-h" | "--help" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("ezharness {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            other => return Err(format!("unknown option `{other}` (see --help)")),
        }
        i += 1;
    }
    if a.full && (a.gateway || a.web_ui) {
        return Err("--full-access is for the terminal and --print. In the browser, use its switch; in chat, `!permissions full`".into());
    }
    if a.gateway && (a.print || a.cont || a.resume.is_some() || a.yes || !a.prompt.is_empty()) {
        return Err("gateway takes only -C, -m, --mode, --sandbox and --connector".into());
    }
    if a.web_ui && (a.print || a.cont || a.resume.is_some() || a.yes || !a.prompt.is_empty() || a.doctor.is_some() || a.memory.is_some()) {
        return Err("web takes only -C, -m, --mode, --sandbox, --listen and --public-origin".into());
    }
    if a.listen.is_some() && !a.web_ui {
        return Err("--listen works only with `ezharness web`".into());
    }
    if a.connector.is_some() && !a.gateway {
        return Err("--connector only applies to `ezharness gateway`".into());
    }
    Ok(a)
}

fn print_resume(args: &Args, paths: &paths::Paths) -> Result<Option<String>, String> {
    if args.cont {
        return Ok(session::list(paths).into_iter().next().map(|m| m.id));
    }
    args.resume
        .as_ref()
        .and_then(Option::as_deref)
        .map(|q| {
            session::resolve(paths, q)
                .map(|m| m.id)
                .ok_or_else(|| format!("no session matches \"{q}\""))
        })
        .transpose()
}

fn fail(msg: &str) -> ! {
    eprintln!("ezharness: {msg}");
    std::process::exit(2);
}

fn workspace(root: Option<PathBuf>) -> Result<PathBuf, String> {
    let root = root.unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let root = root.real().map_err(|e| format!("workspace {}: {e}", root.display()))?;
    if !root.is_dir() {
        return Err(format!("workspace {} is not a folder", root.display()));
    }
    if root == std::path::Path::new("/") {
        return Err("refusing to use / as the workspace — the agent is confined to its workspace, so pick a project folder (-C DIR)".into());
    }
    if config::home().real().is_ok_and(|h| root.starts_with(&h) && !root.starts_with(h.join(paths::WORKSPACE))) {
        return Err(format!("refusing to use ezharness's own home folder as the workspace — the agent could change its own settings there. A folder `{}` in it is fine (-C DIR)", paths::WORKSPACE));
    }
    Ok(root)
}

fn main() {
    let raw: Vec<_> = std::env::args_os().skip(1).collect();
    if raw.first().is_some_and(|a| a == wall::BRIDGE) {
        wall::bridge(&raw[1..]);
    }
    let args = parse_args(std::env::args().skip(1).collect()).unwrap_or_else(|e| fail(&e));
    if args.memory.as_ref().is_some_and(|m| m.is_empty() || matches!(m[0].as_str(), "-h" | "--help" | "help")) {
        println!("{}", native_memory::HELP);
        return;
    }
    if let Some(a) = &args.plugins {
        std::process::exit(plugins::cli(&config::home(), a));
    }
    if args.voice {
        std::process::exit(voice::cli(&config::home()));
    }
    if let Some(json) = args.doctor {
        std::process::exit(doctor::run(&args, json));
    }
    if let Some(call) = &args.tell {
        let root = args.workspace.clone().map(|dir| workspace(Some(dir)).unwrap_or_else(|e| fail(&e)));
        std::process::exit(tell::cli(&config::home(), root.as_deref(), call));
    }
    let root = workspace(args.workspace.clone()).unwrap_or_else(|e| fail(&e));
    let config::Loaded { mut ai, mut settings, dotenv_keys, dotenv_files, mut notices } = config::load(&root, config::workspace_settings(&root, args.gateway)).unwrap_or_else(|e| fail(&e));
    if let Some(m) = args.model.clone() {
        ai.model = m;
    }
    if !ai.model.trim().is_empty() {
        // Ask early whether the endpoint is ezllm, so the first turn doesn't wait for it.
        let cfg = ai.clone();
        std::thread::spawn(move || llm::ezllm::found(&cfg));
    }
    if let Some(m) = args.mode {
        settings.mode = m;
    }
    if let Some(s) = args.sandbox {
        settings.sandbox = s;
    }
    if args.no_mouse {
        settings.mouse = false;
    }
    let mut paths = paths::Paths::new(settings.home.clone(), root.clone());
    // These are about the whole memory: the folder they run in gets nothing of its own.
    let whole_memory = args.memory.as_deref().is_some_and(|args| args == ["status"] || args.first().is_some_and(|a| a == "backup"));
    if args.sessions {
        println!("{}", list_sessions(&paths));
        return;
    }
    if let Some(jobs) = &args.jobs {
        println!("{}", plain(&jobs::command(&paths, jobs, "ezharness jobs").unwrap_or_else(|e| fail(&plain(&e)))));
        return;
    }
    if !whole_memory {
        match paths.ensure() {
            Err(e) => fail(&format!("could not create {} or {}: {e}", paths.home.display(), paths.state.display())),
            Ok(kept) if !kept.is_empty() => {
                let names: Vec<String> = kept.iter().take(5).map(|p| paths::tilde(p)).collect();
                notices.push(format!("{} has these already, so they were left where they were: {}{}. Keep what you want of them there, then delete them", paths::tilde(&paths.state), names.join(", "), if kept.len() > 5 { " and more" } else { "" }));
            }
            Ok(_) => {}
        }
    }
    if ai.memory_learn && !ai.model.trim().is_empty() {
        native_memory::learn_with_chat(&ai);
    }
    if let Some(args) = &args.memory {
        // Memory plugins take part in some commands: those need them and the sandbox.
        let host = || {
            let (plugins, _) = plugins::Registry::new(&paths.home, &root);
            let sandbox = sandbox::Sandbox::detect(settings.sandbox, &root, &paths.tool_cache(), &[], &[], settings.sandbox_net);
            (plugins.current(), sandbox, ai.run_commands, ai.web)
        };
        let result = providers::maintenance(&paths, args, ai.memory_learn && !ai.model.trim().is_empty(), host).unwrap_or_else(|e| fail(&e));
        println!("{result}");
        return;
    }
    if ai.model.trim().is_empty() {
        eprintln!("{}", config::setup_help());
        std::process::exit(2);
    }
    native_memory::wake(&paths);
    let (plugins, off) = plugins::Registry::new(&paths.home, &root);
    notices.extend(off);
    if cfg!(windows) && !plugins.current().is_empty() {
        notices.push(sandbox::NO_SANDBOX_FOR_PLUGINS.into());
    }
    paths.plugin_skills = plugins.current().iter().flat_map(|p| p.skills.clone()).collect();
    let folders = sandbox::Folders::new(&settings.sandbox_folders, &mut notices);
    // Shell commands may read the files that come with skills.
    let readable: Vec<PathBuf> = plugins.current().iter().filter(|p| !p.skills.is_empty() || !p.commands.is_empty()).map(|p| p.dir.clone()).chain([paths.skills_global()]).collect();
    let sandbox = sandbox::Sandbox::detect(settings.sandbox, &root, &paths.tool_cache(), &readable, &folders.0, settings.sandbox_net).with(folders.clone()).project(&paths.state);
    if settings.sandbox != SandboxPref::Off && settings.sandbox != SandboxPref::Auto && !sandbox.active() {
        fail(&format!("the requested sandbox is not available here: {}", sandbox.note));
    }
    let mode = settings.mode;
    let rt = Arc::new(Runtime {
        soul: Mutex::new(soul::load(&paths)),
        jail: sandbox::Jail::new(root).with(folders).project(&paths.state),
        sandbox,
        paths,
        child_env: shell::ChildEnv { remove: dotenv_keys },
        settings,
        dotenv_files,
        plugins,
        notices,
    });

    if args.gateway {
        providers::keep_up(&rt, &ai);
        // In the owner's private chat, the safety check answers for them. Elsewhere, they're asked.
        std::process::exit(gateway::run(ai, rt, args.mode.unwrap_or(Mode::Auto), args.connector));
    }

    if args.web_ui {
        providers::keep_up(&rt, &ai);
        web_ui::run(ai, rt, args.mode.unwrap_or(Mode::Ask), args.listen, args.public_origin)
            .unwrap_or_else(|e| fail(&e));
        return;
    }

    let mut prompt = args.prompt.join(" ");
    // What's piped in can be anything, like a page.
    let typed = Some(prompt.clone()).filter(|p| !p.trim().is_empty() && p != "-");
    let tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if args.print || !tty {
        // Piped input is the prompt, or context for the prompt given as arguments
        // (`git diff | ezharness -p "review this"`).
        if !std::io::stdin().is_terminal() {
            // Started by a program, it may be open with nothing ever coming.
            let (read, reading) = std::sync::mpsc::channel::<()>();
            std::thread::spawn(move || {
                if reading.recv_timeout(std::time::Duration::from_secs(3)) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                    eprintln!("waiting for the end of the piped input. If nothing is piped in, add < /dev/null");
                }
            });
            let piped = piped(std::io::stdin());
            drop(read);
            if prompt.trim().is_empty() || prompt == "-" {
                prompt = piped;
            } else if !piped.trim().is_empty() {
                prompt = format!("{}\n\n<stdin>\n{}\n</stdin>", prompt.trim(), piped.trim_end());
            }
        }
        if prompt.trim().is_empty() {
            fail("no prompt given (pass it as arguments or on stdin)");
        }
        let resume = print_resume(&args, &rt.paths).unwrap_or_else(|e| fail(&e));
        std::process::exit(headless(ai, rt, mode, prompt, typed, (args.yes, args.full), resume));
    }

    providers::keep_up(&rt, &ai);
    let mut app = ui::App::new(ai, rt.clone(), mode);
    if args.cont {
        match session::list(&rt.paths).first() {
            Some(m) => app.load_session(&m.id.clone()),
            None => app.command("/sessions"),
        }
    } else if let Some(r) = &args.resume {
        match r {
            Some(q) => match session::resolve(&rt.paths, q) {
                Some(m) => app.load_session(&m.id),
                None => app.command(&format!("/resume {q}")),
            },
            None => app.command("/resume"),
        }
    }
    for n in &rt.notices {
        app.note(ui::Level::Warn, n);
    }
    if args.full {
        app.command("/permissions full yes");
    }
    if let Err(e) = ui::run(app, (!prompt.trim().is_empty()).then_some(prompt)) {
        ui::restore_terminal();
        fail(&format!("terminal error: {e}"));
    }
}

/// What's piped in, whatever its encoding, up to 2 MB.
fn piped(input: impl Read) -> String {
    const MOST: usize = 2_000_000;
    let mut bytes = Vec::new();
    let _ = input.take(MOST as u64 + 1).read_to_end(&mut bytes);
    let cut = bytes.len() > MOST;
    bytes.truncate(MOST);
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if cut {
        text.push_str("\n…[cut: only the first 2 MB were read]");
    }
    text
}

static INTERRUPTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

extern "C" fn on_sigint(_: libc::c_int) {
    if INTERRUPTS.fetch_add(1, Ordering::SeqCst) >= 1 {
        // Second Ctrl+C: leave now.
        unsafe { libc::_exit(130) };
    }
}

/// `--print`: one turn, reply on stdout, activity on stderr.
fn headless(cfg: config::AiConfig, rt: Arc<Runtime>, mode: Mode, prompt: String, typed: Option<String>, (yes, full): (bool, bool), resume: Option<String>) -> i32 {
    unsafe {
        libc::signal(libc::SIGINT, on_sigint as *const () as libc::sighandler_t);
    }
    for n in &rt.notices {
        eprintln!("ezharness: {n}");
    }
    let (tx, rx) = mpsc::channel();
    let mut conv = conv::Conversation::new(cfg, rt, mode);
    // With --yes, the user said yes up front: the safety check doesn't answer for them.
    conv.ctl.user_answers.store(yes, Ordering::Relaxed);
    if full {
        conv.ctl.set_full(true);
        eprintln!("ezharness: full access is on: no sandbox, approvals, safety check or workspace limits");
    }
    if let Some(id) = resume.as_deref()
        && let Err(e) = conv.load(id)
    {
        eprintln!("ezharness: {e}");
        return 2;
    }
    *rt::lock(&conv.ctl.original_text) = typed;
    if let Err(e) = conv.start_turn(prompt.trim(), tx, false) {
        eprintln!("ezharness: {e}");
        return 2;
    }
    let ctl = conv.ctl.clone();

    let color = std::io::stderr().is_terminal();
    let paint = |code: &str, s: &str| if color { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() };
    let mut out = std::io::stdout();
    let mut at_line_start = true;
    let cancel_sent = AtomicBool::new(false);
    loop {
        if INTERRUPTS.load(Ordering::SeqCst) > 0 && !cancel_sent.swap(true, Ordering::SeqCst) {
            ctl.cancel.store(true, Ordering::SeqCst);
            eprintln!("{}", paint("33", "interrupting… (ctrl+c again to quit now)"));
        }
        let ev = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(ev) => ev,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return 1,
        };
        // The answer so far has a line of its own.
        if !at_line_start && matches!(ev, Ev::Ask(_) | Ev::Warn(_) | Ev::Info(_) | Ev::Compacted { .. }) {
            let _ = writeln!(out);
            at_line_start = true;
        }
        match ev {
            Ev::Delta(d) => {
                let _ = out.write_all(d.as_bytes());
                let _ = out.flush();
                at_line_start = d.ends_with('\n');
            }
            Ev::GoingOn { .. } => {
                let _ = writeln!(out, "{}", if at_line_start { "" } else { "\n" });
                at_line_start = true;
            }
            Ev::ToolStart { verb, detail, depth, .. } => {
                if !at_line_start {
                    let _ = writeln!(out);
                    at_line_start = true;
                }
                eprintln!("{}", paint("2", &format!("{}● {verb} {detail}", "  ".repeat(depth as usize + 1))));
            }
            Ev::ToolEnd { ok, summary, .. } => {
                if !summary.is_empty() {
                    eprintln!("{}", paint(if ok { "2" } else { "31" }, &format!("    ⎿ {summary}")));
                }
            }
            Ev::Ask(a) => {
                let d = if yes { Decision::Yes } else { Decision::No(Some("this is a non-interactive run (--print) and that action needs approval, so it was not run. Do without it if you can and mention it in your answer; the user can rerun with --yes to allow it.".into())) };
                eprintln!("{}", paint("33", &format!("    {} {} — {}", if yes { "approved:" } else { "needs approval (skipped):" }, a.title, a.body.lines().next().unwrap_or(""))));
                let _ = a.reply.send(d);
            }
            Ev::Question(q) => {
                let _ = q.reply.send(None);
            }
            Ev::File(_) => {} // only in a chat
            Ev::Checked { report, .. } => {
                let _ = writeln!(out, "{}\n{report}", if at_line_start { "" } else { "\n" });
                at_line_start = true;
            }
            Ev::Warn(w) => eprintln!("{}", paint("33", &format!("warning: {w}"))),
            Ev::Info(i) => eprintln!("{}", paint("2", &i)),
            Ev::Compacted { .. } => eprintln!("{}", paint("2", "(compacted earlier context)")),
            Ev::Done { msgs, summary, error, rounds, took, used } => {
                if !at_line_start {
                    let _ = writeln!(out);
                }
                if let Err(e) = conv.finish_status(msgs, summary, &used, error.is_none()) {
                    eprintln!("{}", paint("33", &e));
                }
                eprintln!("{}", paint("2", &format!("{} · session {}", llm::usage::stats(rounds, took, used), conv.meta.id)));
                return match error {
                    None => 0,
                    Some(e) if e == "cancelled" => 130,
                    Some(e) => {
                        eprintln!("{}", paint("31", &format!("error: {e}")));
                        1
                    }
                };
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_switch_takes_no_value() {
        for raw in ["--full-access=false", "--yes=no", "--print=x"] {
            assert!(super::parse_args(vec![raw.into()]).is_err(), "{raw}");
        }
        assert!(super::parse_args(vec!["--mode=plan".into(), "--".into(), "--yes=no".into()]).is_ok());
    }

    #[test]
    fn commands_are_told_from_prompts() {
        let parse = |line: &str| super::parse_args(line.split(' ').map(str::to_owned).collect());
        assert!(parse("sessions").unwrap().sessions && parse("-C /tmp sessions").unwrap().sessions);
        assert_eq!(parse("jobs").unwrap().jobs, Some(String::new()));
        assert_eq!(parse("-C /tmp jobs pause 2").unwrap().jobs.as_deref(), Some("pause 2"));
        for prompt in ["jobs are failing, why?", "sessions are slow", "hello", "test", "-p doctr", "-p jobs", "-- doctr", "doctr is broken"] {
            let args = parse(prompt).unwrap();
            assert!(!args.prompt.is_empty() && args.jobs.is_none() && !args.sessions, "{prompt}");
        }
        for (typo, meant) in [("doctr", "doctor"), ("job", "jobs"), ("session", "sessions"), ("-C /tmp plugin", "plugins")] {
            assert!(parse(typo).err().unwrap().contains(&format!("Did you mean `{meant}`?")), "{typo}");
        }
    }

    #[test]
    fn an_option_is_not_a_mistyped_command() {
        let parse = |arg: &str| super::parse_args(vec![arg.into()]);
        for option in ["--jobs", "--web", "--helps"] {
            assert!(parse(option).err().unwrap().contains("unknown option"), "{option}");
        }
    }

    /// A line that ends in `\\` in the source loses the spaces of the next one.
    #[test]
    fn the_help_lines_up_and_names_every_option() {
        let source = include_str!("main.rs");
        for flag in ["--print", "--workspace", "--model", "--mode", "--continue", "--resume", "--sandbox", "--yes", "--full-access", "--no-mouse", "--listen", "--public-origin", "--connector", "--help", "--version"] {
            assert!(source.contains(&format!("\"{flag}\"")), "{flag} is gone");
            let line = super::USAGE.split("OPTIONS").nth(1).unwrap().lines().find(|l| l.contains(flag)).unwrap_or_else(|| panic!("{flag} isn't in the help"));
            assert!(line.starts_with("  -") || line.starts_with("      --"), "{line}");
        }
        assert_eq!(super::plain("a\\_b `!jobs` \\\\ \\#1"), "a_b !jobs \\ #1");
    }

    #[test]
    fn piped_input_is_never_dropped() {
        assert_eq!(super::piped(&b"caf\xe9 fran\xe7ais"[..]), "caf\u{fffd} fran\u{fffd}ais");
        let long = "é".repeat(1_000_001);
        let text = super::piped(long.as_bytes());
        assert!(text.starts_with("éé") && text.ends_with("only the first 2 MB were read]"));
        assert_eq!(super::piped(&b"short"[..]), "short");
    }

    #[test]
    fn print_resume_keeps_a_prompt_that_matches_the_session_query() {
        for raw in [
            &["-p", "--resume=abc", "abc"][..],
            &["-p", "--resume", "abc", "abc"],
        ] {
            let args = super::parse_args(raw.iter().map(ToString::to_string).collect()).unwrap();
            assert_eq!(args.resume, Some(Some("abc".into())));
            assert_eq!(args.prompt, ["abc"]);
        }
    }

    #[test]
    fn print_resume_reports_an_unknown_session() {
        let base = std::env::temp_dir().join(format!("ezh-print-resume-{}", std::process::id()));
        let paths = crate::paths::Paths::new(base.join("home"), base.join("workspace"));
        paths.ensure().unwrap();
        let args =
            super::parse_args(vec!["-p".into(), "--resume=missing".into(), "hello".into()]).unwrap();
        let result = super::print_resume(&args, &paths);
        std::fs::remove_dir_all(base).unwrap();
        assert_eq!(result, Err("no session matches \"missing\"".into()));
    }

    #[test]
    fn listen_takes_an_address_with_or_without_a_port() {
        assert_eq!(super::listen_address("0.0.0.0:9000").unwrap().to_string(), "0.0.0.0:9000");
        assert_eq!(super::listen_address("0.0.0.0").unwrap().to_string(), "0.0.0.0:8765");
        assert_eq!(super::listen_address("[::]").unwrap().to_string(), "[::]:8765");
        assert!(super::listen_address("example.com:80").is_err());
    }

    #[test]
    fn public_origin_is_only_available_to_the_browser_server() {
        assert!(super::parse_args(vec!["web".into(), "--public-origin=https://example.test".into()]).is_ok());
        assert!(super::parse_args(vec!["--public-origin=https://example.test".into()]).is_err());
        for url in ["http://example.test", "https://user@example.test", "https://example.test/chat",
                    "https://example.test/#token", "https://example.test:invalid", "https://example.test?foo=bar"] {
            assert!(super::parse_args(vec!["web".into(), format!("--public-origin={url}")]).is_err());
        }
    }
}
