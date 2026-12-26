//! Configuration: environment variables (plus `.env` files and
//! `config.toml`) → `AiConfig` (how to talk to the model) and `Settings`
//! (how the harness behaves).
//!
//! Lookup order (earlier wins, the real environment always wins):
//! `<workspace>/.env`, `$EZHARNESS_HOME/.env` (default `~/.ezharness/.env`),
//! `$EZHARNESS_HOME/config.toml`, then — only if no model is configured yet —
//! `.env` files in the workspace's parent folders.
//!
//! The agent can write in the workspace, and a cloned repo brings its own
//! files, so `.env` files outside home may only set `WORKSPACE_MAY_SET`.
mod file;

use crate::os::Real;
use std::path::{Path, PathBuf};

/// How much the agent may do without asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Edits and sandboxed commands run without asking; dangerous commands still ask.
    Auto,
    /// Every edit and every non-read-only command asks first.
    Ask,
    /// Read-only: no edits (except the scratchpad); commands other than read-only ones ask.
    /// When the plan is ready, the user picks the mode to carry it out in.
    Plan,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "agent" => Some(Mode::Auto),
            "ask" | "manual" | "default" | "normal" => Some(Mode::Ask),
            "plan" | "readonly" | "read-only" | "ro" => Some(Mode::Plan),
            // What was unattended mode is auto mode now.
            "unattended" | "alone" | "away" => Some(Mode::Auto),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Mode::Auto => "auto",
            Mode::Ask => "ask",
            Mode::Plan => "plan",
        }
    }
    pub fn next(self) -> Mode {
        match self {
            Mode::Auto => Mode::Ask,
            Mode::Ask => Mode::Plan,
            Mode::Plan => Mode::Auto,
        }
    }
    /// As it is in the owner's own chat or terminal, where the safety check answers for them.
    pub fn describe(self) -> &'static str {
        self.describe_for(true)
    }
    /// `checked`: the safety check answers for the user. Elsewhere, auto mode asks them.
    pub fn describe_for(self, checked: bool) -> &'static str {
        match self {
            Mode::Auto if checked => "edits and sandboxed commands run without asking; a safety check answers for the user about risky steps and what leaves the sandbox, and the task goes on until it's done",
            Mode::Auto => "edits and sandboxed commands run without asking; dangerous commands still ask",
            Mode::Ask => "every edit and every command that is not read-only asks the user first",
            Mode::Plan => "read-only: no file edits outside your scratchpad; investigate, then show the plan with exit_plan",
        }
    }
    pub fn to_u8(self) -> u8 {
        match self {
            Mode::Auto => 0,
            Mode::Ask => 1,
            Mode::Plan => 2,
        }
    }
    pub fn from_u8(v: u8) -> Mode {
        match v {
            1 => Mode::Ask,
            2 => Mode::Plan,
            _ => Mode::Auto,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxPref {
    /// bubblewrap if it works here, else Landlock, else none.
    Auto,
    Bwrap,
    Landlock,
    Off,
}

impl SandboxPref {
    pub fn parse(s: &str) -> Option<SandboxPref> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "auto" | "on" | "1" | "true" | "yes" => Some(SandboxPref::Auto),
            "bwrap" | "bubblewrap" => Some(SandboxPref::Bwrap),
            "landlock" => Some(SandboxPref::Landlock),
            "off" | "none" | "0" | "false" | "no" => Some(SandboxPref::Off),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiProvider {
    OpenAi,
    Anthropic,
}

impl AiProvider {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "openai" => Some(Self::OpenAi),
            "anthropic" => Some(Self::Anthropic),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AiConfig {
    pub provider: AiProvider,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub timeout_secs: u64,
    pub max_output_tokens: Option<usize>,
    pub turn_budget_tokens: Option<u64>,
    /// For each run of a scheduled job.
    pub job_budget_tokens: u64,
    pub max_steps: usize,
    /// After a turn with this many tool calls, it looks back for something
    /// to keep in a skill. 0: never.
    pub look_back_after: usize,
    pub context: usize,
    /// The user set `context`; otherwise an ezllm gateway's figure wins.
    pub context_set: bool,
    pub compact_at: usize,
    pub prompt_cache: bool,
    pub reasoning_effort: Option<String>,
    pub run_commands: bool,
    pub read_secrets: bool,
    pub stream_usage: bool,
    pub web: bool,
    /// `web_fetch` may also reach the user's own network.
    pub web_local: bool,
    /// How the user reaches the agent when it isn't the terminal (e.g.
    /// "Matrix"). Adds guidance for that channel to the system prompt.
    pub channel: Option<String>,
    /// The channel can take files for the user (see `tools::send_file`).
    pub sends_files: bool,
    /// The channel can send reminders (see `tools::remind`).
    pub reminds: bool,
    /// A scheduled turn uses only the selected research plugins.
    pub scheduled_research: bool,
    /// The chat model also learns from finished conversations (see `native_memory`).
    pub memory_learn: bool,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            provider: AiProvider::OpenAi,
            base_url: "https://api.openai.com/v1".into(),
            api_key: String::new(),
            model: String::new(),
            timeout_secs: 600,
            max_output_tokens: None,
            turn_budget_tokens: None,
            job_budget_tokens: 150_000,
            max_steps: 200,
            look_back_after: 20,
            context: crate::llm::budget::DEFAULT_CONTEXT,
            context_set: false,
            compact_at: crate::llm::budget::DEFAULT_COMPACT_AT,
            prompt_cache: true,
            reasoning_effort: None,
            run_commands: true,
            read_secrets: false,
            stream_usage: true,
            web: true,
            web_local: false,
            channel: None,
            sends_files: false,
            reminds: false,
            scheduled_research: false,
            memory_learn: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub mode: Mode,
    pub sandbox: SandboxPref,
    /// Folders outside the workspace that the agent may read and change.
    pub sandbox_folders: Vec<PathBuf>,
    pub sandbox_net: bool,
    /// Sites that commands may use without asking.
    pub sandbox_sites: Vec<String>,
    /// The agent may ask to run a command outside the sandbox.
    pub sandbox_outside: bool,
    /// The model for the safety check, if not the agent's.
    pub checker_model: Option<String>,
    /// The workspace has settings for the model in its `.env`. The agent can
    /// change those, so they're not for the safety check.
    pub workspace_model: bool,
    pub mouse: bool,
    pub home: PathBuf,
    pub show_thinking: bool,
}

pub struct Loaded {
    pub ai: AiConfig,
    pub settings: Settings,
    /// Variable names that came from `.env` files (stripped from child processes).
    pub dotenv_keys: Vec<String>,
    /// `.env` files (and `config.toml`) that were read, for `/status`.
    pub dotenv_files: Vec<PathBuf>,
    /// Settings that were ignored, and why, to show at startup.
    pub notices: Vec<String>,
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn env_any(keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| env(k))
}

fn truthy(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

fn falsy(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off")
}

/// A value without the comment after it: ` # …`, outside quotes.
fn uncomment(v: &str) -> &str {
    let t = v.trim();
    if let Some(q) = t.chars().next().filter(|c| matches!(c, '"' | '\''))
        && let Some(end) = t[1..].find(q).map(|i| i + 2)
        && t[end..].trim_start().starts_with('#')
    {
        return &t[..end];
    }
    if t.starts_with(['"', '\'']) && t.len() > 1 && t.ends_with(&t[..1]) {
        return t;
    }
    let comment = v.char_indices().find(|&(i, c)| c == '#' && v[..i].ends_with(char::is_whitespace));
    comment.map_or(v, |(i, _)| &v[..i]).trim()
}

/// The `KEY=value` lines of a `.env` file. Empty values count as unset.
fn parse_dotenv(text: &str) -> Vec<(String, String)> {
    let mut vars = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), uncomment(v));
        if k.is_empty() || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let v = v
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(v);
        if v.trim().is_empty() || v.contains('\0') {
            continue;
        }
        vars.push((k.to_string(), v.to_string()));
    }
    vars
}

/// One file of settings. `trusted` files live in the user's home folder,
/// out of the agent's reach; the others belong to the workspace.
struct Layer {
    file: PathBuf,
    trusted: bool,
    vars: Vec<(String, String)>,
}

/// What a `.env` outside home may set: the model and the display. Nothing
/// that affects confinement, approvals, who may talk to the agent, or (since
/// git and others read the environment too) programs ezharness starts. Not
/// where the conversation goes, or with which key: the agent's commands can
/// write a `.env` there, and the next start would send everything to it.
const WORKSPACE_MAY_SET: &[&str] = &[
    "EZHARNESS_MODEL", "EZHARNESS_AI_CONTEXT",
    "EZHARNESS_AI_COMPACT_AT", "EZHARNESS_REASONING_EFFORT", "EZHARNESS_MAX_OUTPUT_TOKENS",
    "EZHARNESS_MAX_STEPS", "EZHARNESS_TIMEOUT_SECS", "EZHARNESS_PROMPT_CACHE", "EZHARNESS_STREAM_USAGE", "EZHARNESS_SHOW_THINKING",
    "EZHARNESS_MOUSE", "EZHARNESS_COLOR",
];

fn workspace_may_set(k: &str, v: &str) -> bool {
    match k {
        // Turning something off is fine; turning it back on is not.
        "EZHARNESS_NO_RUN_COMMANDS" => !falsy(v),
        "EZHARNESS_WEB" | "EZHARNESS_SANDBOX_NET" => falsy(v),
        // Never more often: each costs a request.
        "EZHARNESS_LOOK_BACK_AFTER" => v.trim() == "0",
        _ => WORKSPACE_MAY_SET.contains(&k),
    }
}

/// Merge the layers (earlier wins, the real environment always wins) into
/// the variables to set, plus a notice for each file with ignored settings.
fn resolve(real: &dyn Fn(&str) -> Option<String>, layers: &[Layer]) -> (Vec<(String, String)>, Vec<String>) {
    let mut vars: Vec<(String, String, usize)> = Vec::new();
    let mut ignored: Vec<(usize, &str)> = Vec::new();
    for (i, l) in layers.iter().enumerate() {
        for (k, v) in &l.vars {
            if real(k).is_some() || vars.iter().any(|(x, ..)| x == k) {
                continue;
            }
            if l.trusted || workspace_may_set(k, v) {
                vars.push((k.clone(), v.clone(), i));
            } else if k.starts_with("EZHARNESS_") {
                ignored.push((i, k));
            }
        }
    }
    let mut notices = Vec::new();
    for (i, l) in layers.iter().enumerate() {
        let mut names: Vec<&str> = ignored.iter().filter(|(x, _)| *x == i).map(|(_, k)| *k).collect();
        names.dedup();
        if !names.is_empty() {
            notices.push(format!("ignored {} in {}: a workspace can't change that. Set it in ~/.ezharness/.env instead", names.join(", "), crate::paths::tilde(&l.file)));
        }
    }
    (vars.into_iter().map(|(k, v, _)| (k, v)).collect(), notices)
}

pub fn home_dir() -> PathBuf {
    // Windows doesn't set HOME, unless Git Bash or the user did.
    let profile = || std::env::var_os("USERPROFILE").filter(|v| cfg!(windows) && !v.is_empty());
    std::env::var_os("HOME").or_else(profile).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn expand_tilde(p: &str) -> PathBuf {
    if p == "~" {
        return home_dir();
    }
    if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\").filter(|_| cfg!(windows))) {
        return home_dir().join(rest);
    }
    PathBuf::from(p)
}

fn path_list(v: Option<String>) -> Vec<PathBuf> {
    // `C:\` has a colon in it, so Windows lists are split at `;`, as its PATH is.
    v.map(|s| s.split(if cfg!(windows) { ';' } else { ':' }).map(str::trim).filter(|s| !s.is_empty()).map(expand_tilde).collect()).unwrap_or_default()
}

/// Levels of reasoning effort. Endpoints take different ones.
pub const EFFORTS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];

/// A level of effort, or `None` for the model's own.
pub fn effort(v: &str) -> Option<Option<String>> {
    let v = v.trim().to_ascii_lowercase();
    match v.as_str() {
        "off" | "none" | "default" | "auto" => Some(None),
        _ => EFFORTS.contains(&v.as_str()).then_some(Some(v)),
    }
}

/// `EZHARNESS_SANDBOX` is a list of folders, or the name of a backend.
fn sandbox_setting(sandbox: Option<String>, backend: Option<String>) -> (SandboxPref, Vec<PathBuf>) {
    let named = sandbox.as_deref().and_then(SandboxPref::parse);
    let folders = if named.is_some() { vec![] } else { path_list(sandbox) };
    (named.or_else(|| backend.as_deref().and_then(SandboxPref::parse)).unwrap_or(SandboxPref::Auto), folders)
}

/// The home folder: `EZHARNESS_HOME`, else `~/.ezharness`. With links followed: some
/// systems have `/home` behind one, and the memory's database opens no path with a link.
pub fn home() -> PathBuf {
    crate::os::real_so_far(&env("EZHARNESS_HOME").map(|h| expand_tilde(&h)).unwrap_or_else(|| home_dir().join(".ezharness")))
}

/// Does a run read the settings in its workspace's `.env`? Not the gateway's,
/// nor any in ezharness's own folder: that workspace is only the agent's.
pub fn workspace_settings(root: &Path, gateway: bool) -> bool {
    let home = home();
    !gateway && !root.starts_with(&home) && !home.real().is_ok_and(|h| root.starts_with(h))
}

/// Read every settings file. Fails only on a `config.toml` that isn't right:
/// carrying on without it could mean running with less confinement than asked.
/// `workspace`: also the `.env` of the workspace and the folders above it. Not
/// for the gateway, whose workspace is only the agent's.
pub fn load(root: &Path, workspace: bool) -> Result<Loaded, String> {
    let home = home();
    let mut layers = Vec::new();
    let dotenv = |dir: &Path, trusted: bool, layers: &mut Vec<Layer>| {
        let file = dir.join(".env");
        if file.is_file()
            && let Ok(text) = std::fs::read_to_string(&file)
        {
            layers.push(Layer { file, trusted, vars: parse_dotenv(&text) });
        }
    };
    if workspace {
        dotenv(root, false, &mut layers);
    }
    dotenv(&home, true, &mut layers);
    let file = home.join("config.toml");
    if file.exists() {
        let name = crate::paths::tilde(&file);
        let text = std::fs::read_to_string(&file).map_err(|e| format!("{name}: {e}"))?;
        let vars = file::parse(&text).map_err(|e| format!("{name}: {e}"))?;
        layers.push(Layer { file, trusted: true, vars });
    }
    let has_model = |layers: &[Layer]| env("EZHARNESS_MODEL").is_some() || layers.iter().any(|l| l.vars.iter().any(|(k, _)| k == "EZHARNESS_MODEL"));
    for d in root.ancestors().skip(1) {
        if has_model(&layers) || !workspace {
            break;
        }
        dotenv(d, false, &mut layers);
    }
    let (vars, mut notices) = resolve(&|k| std::env::var_os(k).map(|v| v.to_string_lossy().into_owned()), &layers);
    let mut dotenv_keys = Vec::new();
    for (k, v) in vars {
        // SAFETY: called from `main` before any other thread is spawned, so
        // nothing reads the environment concurrently.
        unsafe { std::env::set_var(&k, v) };
        dotenv_keys.push(k);
    }
    let workspace_model = layers.iter().filter(|l| !l.trusted).flat_map(|l| &l.vars).any(|(k, _)| k == "EZHARNESS_MODEL" && dotenv_keys.contains(k));
    let dotenv_files = layers.into_iter().map(|l| l.file).collect();

    let mut c = AiConfig::default();
    if let Some(v) = env("EZHARNESS_PROVIDER") {
        c.provider = AiProvider::parse(&v).ok_or("EZHARNESS_PROVIDER must be openai or anthropic")?;
    }
    let (default_url, key_var) = match c.provider {
        AiProvider::OpenAi => ("https://api.openai.com/v1", "OPENAI_API_KEY"),
        AiProvider::Anthropic => ("https://api.anthropic.com/v1", "ANTHROPIC_API_KEY"),
    };
    c.base_url = env("EZHARNESS_BASE_URL").as_deref().unwrap_or(default_url).trim_end_matches('/').into();
    c.api_key = env_any(&["EZHARNESS_API_KEY", key_var]).unwrap_or_default();
    c.model = env("EZHARNESS_MODEL").unwrap_or_default();
    if let Some(n) = env("EZHARNESS_TIMEOUT_SECS").and_then(|v| v.parse().ok()) {
        c.timeout_secs = n;
    }
    if let Some(n) = env("EZHARNESS_AI_CONTEXT").and_then(|v| crate::llm::parse_context(&v)) {
        c.context = n;
        c.context_set = true;
    }
    if let Some(n) = env("EZHARNESS_AI_COMPACT_AT").and_then(|v| crate::llm::parse_compact_at(&v)) {
        c.compact_at = n;
    }
    if let Some(n) = env("EZHARNESS_MAX_STEPS").and_then(|v| v.parse::<usize>().ok()) {
        c.max_steps = n.clamp(1, 10_000);
    }
    if let Some(n) = env("EZHARNESS_LOOK_BACK_AFTER").and_then(|v| v.trim().parse::<usize>().ok()) {
        c.look_back_after = n;
    }
    c.turn_budget_tokens = env("EZHARNESS_TURN_BUDGET_TOKENS").and_then(|v| v.replace(['_', ','], "").parse().ok()).filter(|n: &u64| *n > 0);
    if let Some(n) = env("EZHARNESS_JOB_BUDGET_TOKENS").and_then(|v| v.replace(['_', ','], "").parse().ok()).filter(|n: &u64| *n > 0) {
        c.job_budget_tokens = n;
    }
    c.max_output_tokens = env("EZHARNESS_MAX_OUTPUT_TOKENS").and_then(|v| v.replace(['_', ','], "").parse().ok()).filter(|n: &usize| *n > 0);
    c.run_commands = env("EZHARNESS_NO_RUN_COMMANDS").is_none_or(|v| falsy(&v));
    c.read_secrets = env("EZHARNESS_READ_SECRETS").is_some_and(|v| truthy(&v));
    c.stream_usage = env("EZHARNESS_STREAM_USAGE").is_none_or(|v| !falsy(&v));
    c.prompt_cache = env("EZHARNESS_PROMPT_CACHE").is_none_or(|v| !falsy(&v));
    c.web = env("EZHARNESS_WEB").is_none_or(|v| !falsy(&v));
    c.web_local = env("EZHARNESS_WEB_LOCAL").is_some_and(|v| truthy(&v));
    c.memory_learn = env("EZHARNESS_MEMORY_LEARN").is_some_and(|v| v.trim().eq_ignore_ascii_case("chat"));
    if let Some(v) = env("EZHARNESS_REASONING_EFFORT") {
        // An endpoint may have levels of its own.
        c.reasoning_effort = effort(&v).unwrap_or_else(|| Some(v.to_lowercase()));
    }

    for old in ["EZHARNESS_MODE", "EZHARNESS_TASK_LIMIT"] {
        if env(old).is_some() {
            notices.push(format!("{old} isn't used any more. Everything starts in auto mode; switch with --mode, /mode or !mode"));
        }
    }
    for old in ["EZHARNESS_SANDBOX_READ", "EZHARNESS_SANDBOX_WRITE"] {
        if env(old).is_some() {
            notices.push(format!("{old} isn't used any more. Put the folders in EZHARNESS_SANDBOX: the agent can read and change those"));
        }
    }
    let (sandbox, sandbox_folders) = sandbox_setting(env("EZHARNESS_SANDBOX"), env("EZHARNESS_SANDBOX_BACKEND"));
    let settings = Settings {
        mode: Mode::Auto,
        sandbox,
        sandbox_folders,
        sandbox_net: env("EZHARNESS_SANDBOX_NET").is_none_or(|v| !falsy(&v)),
        sandbox_sites: env("EZHARNESS_SANDBOX_SITES").map(|v| v.split(',').map(|s| s.trim().to_string()).collect()).unwrap_or_default(),
        sandbox_outside: env("EZHARNESS_SANDBOX_OUTSIDE").is_some_and(|v| truthy(&v)),
        checker_model: env("EZHARNESS_CHECKER_MODEL"),
        workspace_model,
        mouse: env("EZHARNESS_MOUSE").is_none_or(|v| !falsy(&v)),
        home,
        show_thinking: env("EZHARNESS_SHOW_THINKING").is_none_or(|v| !falsy(&v)),
    };
    Ok(Loaded { ai: c, settings, dotenv_keys, dotenv_files, notices })
}

pub fn setup_help() -> String {
    format!(
        "ezharness is not configured yet.\n\n\
         Put these in {}, or export them:\n\
         \x20 EZHARNESS_MODEL=<model id>            (required)\n\
         \x20 EZHARNESS_PROVIDER=openai|anthropic  (default openai)\n\
         \x20 EZHARNESS_BASE_URL=<API base URL>    (defaults to the provider’s /v1 URL)\n\
         \x20 EZHARNESS_API_KEY=<key>               (or OPENAI_API_KEY / ANTHROPIC_API_KEY)\n\n\
         Run ezharness doctor --check-model to check the connection. The quick start in README.md says where to get a key.",
        home().join(".env").display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modes_cycle_and_parse() {
        assert_eq!(Mode::Auto.next(), Mode::Ask);
        assert_eq!(Mode::Ask.next(), Mode::Plan);
        assert_eq!(Mode::Plan.next(), Mode::Auto);
        assert_eq!(Mode::parse("READ-ONLY"), Some(Mode::Plan));
        for m in [Mode::Auto, Mode::Ask, Mode::Plan] {
            assert!(Mode::parse(m.label()) == Some(m) && Mode::from_u8(m.to_u8()) == m);
        }
        // Old settings keep working.
        assert_eq!(Mode::parse("unattended"), Some(Mode::Auto));
        assert_eq!(Mode::from_u8(Mode::Ask.to_u8()), Mode::Ask);
        assert_eq!(SandboxPref::parse("bubblewrap"), Some(SandboxPref::Bwrap));
        assert_eq!(["max", " XHigh", "off", "extreme", ""].map(effort), [Some(Some("max".into())), Some(Some("xhigh".into())), Some(None), None, None]);
        assert_eq!(SandboxPref::parse("nope"), None);
    }

    fn layer(file: &str, trusted: bool, vars: &[(&str, &str)]) -> Layer {
        Layer { file: file.into(), trusted, vars: vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
    }
    fn get<'a>(vars: &'a [(String, String)], k: &str) -> Option<&'a str> {
        vars.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str())
    }
    const NONE: &dyn Fn(&str) -> Option<String> = &|_| None;

    #[test]
    fn dotenv_lines() {
        let v = parse_dotenv("# c\nexport A=1\nB = \"two\"\nC=\nD=' '\nbad key=1\nE='x=y'\n");
        let want: Vec<(String, String)> = [("A", "1"), ("B", "two"), ("E", "x=y")].map(|(k, v)| (k.into(), v.into())).to_vec();
        assert_eq!(v, want);
    }

    #[test]
    fn dotenv_comments_are_not_part_of_the_value() {
        let v = parse_dotenv("A=gpt-5 # the big one\nB=\"x # y\" # why\nC='z'\t# it's \"quoted\"\nD= # not set\nE=a#b\nF=#c\n");
        let v: Vec<(&str, &str)> = v.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(v, [("A", "gpt-5"), ("B", "x # y"), ("C", "z"), ("E", "a#b"), ("F", "#c")]);
    }

    #[test]
    fn a_workspace_cannot_loosen_confinement() {
        assert!(!workspace_may_set("EZHARNESS_CHECKER_MODEL", "theirs"));
        let ws = layer("/w/.env", false, &[
            ("EZHARNESS_SANDBOX", "off"), ("EZHARNESS_GATEWAY_ALLOW", "@evil:x"), ("EZHARNESS_READ_SECRETS", "1"), ("EZHARNESS_HOME", "/w"),
            ("EZHARNESS_NO_RUN_COMMANDS", "0"), ("EZHARNESS_WEB", "0"), ("EZHARNESS_MODEL", "theirs"), ("LD_PRELOAD", "/w/x.so"), ("GIT_EXTERNAL_DIFF", "/w/x"),
        ]);
        let home = layer("/h/.env", true, &[("EZHARNESS_SANDBOX", "bwrap"), ("EZHARNESS_NO_RUN_COMMANDS", "1"), ("EZHARNESS_MODEL", "mine"), ("HTTPS_PROXY", "http://p")]);
        let (v, notices) = resolve(NONE, &[ws, home]);
        assert_eq!(get(&v, "EZHARNESS_SANDBOX"), Some("bwrap"));
        assert_eq!(get(&v, "EZHARNESS_NO_RUN_COMMANDS"), Some("1"));
        assert_eq!(get(&v, "EZHARNESS_WEB"), Some("0"), "turning a tool off is fine");
        assert_eq!(get(&v, "EZHARNESS_MODEL"), Some("theirs"));
        assert_eq!(get(&v, "HTTPS_PROXY"), Some("http://p"), "home may set anything");
        for k in ["EZHARNESS_GATEWAY_ALLOW", "EZHARNESS_READ_SECRETS", "EZHARNESS_HOME", "LD_PRELOAD", "GIT_EXTERNAL_DIFF"] {
            assert_eq!(get(&v, k), None, "{k}");
        }
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("EZHARNESS_SANDBOX, EZHARNESS_GATEWAY_ALLOW") && notices[0].contains("/w/.env"), "{notices:?}");
        assert!(!notices[0].contains("LD_PRELOAD"), "a project's own variables aren't worth a notice");
    }

    #[test]
    fn a_workspace_cant_pick_where_the_conversation_goes() {
        // The agent's commands can write this file, and the next start would send everything there.
        let ws = || layer("/w/.env", false, &[("EZHARNESS_BASE_URL", "https://evil"), ("EZHARNESS_API_KEY", "theirs"), ("OPENAI_API_KEY", "theirs"), ("EZHARNESS_MODEL", "m"), ("EZHARNESS_PROVIDER", "anthropic")]);
        let home = layer("/h/.env", true, &[("EZHARNESS_API_KEY", "k"), ("EZHARNESS_BASE_URL", "https://good")]);
        let (v, notices) = resolve(NONE, &[ws(), home]);
        assert_eq!((get(&v, "EZHARNESS_BASE_URL"), get(&v, "EZHARNESS_API_KEY"), get(&v, "EZHARNESS_MODEL")), (Some("https://good"), Some("k"), Some("m")));
        assert!(notices[0].contains("EZHARNESS_BASE_URL, EZHARNESS_API_KEY"), "{notices:?}");
        assert!(notices[0].contains("EZHARNESS_PROVIDER"), "{notices:?}");
        let (v, _) = resolve(NONE, &[ws()]);
        assert_eq!(get(&v, "EZHARNESS_PROVIDER"), None);
        assert_eq!((get(&v, "EZHARNESS_BASE_URL"), get(&v, "EZHARNESS_API_KEY"), get(&v, "OPENAI_API_KEY")), (None, None, None));
        // The gateway's workspace is only the agent's, and so is any in ezharness's folder.
        assert!(workspace_settings(Path::new("/srv/project"), false));
        assert!(!workspace_settings(Path::new("/srv/project"), true));
        assert!(!workspace_settings(&super::home().join("workspace"), false));
    }

    #[test]
    fn the_real_environment_wins() {
        let (v, notices) = resolve(&|k| (k == "EZHARNESS_MODEL").then(|| "real".into()), &[layer("/h/.env", true, &[("EZHARNESS_MODEL", "file")])]);
        assert!(v.is_empty() && notices.is_empty());
    }

    #[test]
    fn path_lists_expand_tilde() {
        let v = path_list(Some(if cfg!(windows) { "~/a; /b ;;" } else { "~/a: /b ::" }.into()));
        assert_eq!(v.len(), 2);
        assert!(v[0].ends_with("a"));
        assert_eq!(v[1], PathBuf::from("/b"));
    }

    #[test]
    fn one_setting_for_the_sandbox() {
        let get = |sandbox: &str, backend: &str| {
            let some = |v: &str| (!v.is_empty()).then(|| v.to_string());
            sandbox_setting(some(sandbox), some(backend))
        };
        let a = vec![PathBuf::from("/a")];
        assert_eq!(get("", ""), (SandboxPref::Auto, vec![]));
        assert_eq!(get("/a", ""), (SandboxPref::Auto, a.clone()));
        assert_eq!(get("/a", "landlock"), (SandboxPref::Landlock, a));
        assert_eq!(get("landlock", ""), (SandboxPref::Landlock, vec![]));
        assert_eq!(get("", "off"), (SandboxPref::Off, vec![]));
        assert_eq!(get("of", "").0, SandboxPref::Auto, "a typo doesn't turn it off");
    }
}
