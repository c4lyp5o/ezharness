//! Local setup diagnostics. Keep report values free of config contents and identifiers.
use crate::gateway;
use crate::paths::Paths;
use crate::sandbox::{Backend, Sandbox};
use crate::{Args, config, native_memory, plugins, voice};
use serde::Serialize;
use crate::os::PermissionsExt;
use std::path::{Path, PathBuf};

#[derive(Serialize)]
struct Check {
    name: &'static str,
    status: &'static str,
    detail: &'static str,
}

#[derive(Serialize)]
struct Report {
    schema_version: u32,
    ezharness_version: &'static str,
    release_id: Option<String>,
    gateway_protocol: u32,
    checks: Vec<Check>,
}

impl Report {
    fn add(&mut self, name: &'static str, status: &'static str, detail: &'static str) {
        self.checks.push(Check {
            name,
            status,
            detail,
        });
    }

    fn check(&mut self, name: &'static str, ok: bool, pass: &'static str, warn: &'static str) {
        let (status, detail) = if ok { ("ok", pass) } else { ("warning", warn) };
        self.add(name, status, detail);
    }
}

pub fn run(args: &Args, json: bool) -> i32 {
    let mut report = Report {
        schema_version: 1,
        ezharness_version: env!("CARGO_PKG_VERSION"),
        release_id: crate::paths::installed_release_id(),
        gateway_protocol: gateway::proto::PROTOCOL,
        checks: vec![],
    };
    let mut locations = Vec::new();
    match crate::workspace(args.workspace.clone()) {
        Ok(root) => {
            report.add("workspace", "ok", "Project folder resolved.");
            locations.push(("Workspace", root.clone()));
            match config::load(&root, config::workspace_settings(&root, args.gateway)) {
                Ok(loaded) => collect(args, &root, &loaded, &mut report, &mut locations),
                Err(_) => report.add("config", "error", "Cannot load profile configuration. Review config.toml using docs/environment.md."),
            }
        }
        Err(_) => report.add(
            "workspace",
            "error",
            "Choose an accessible project folder outside the ezharness profile with -C DIR.",
        ),
    }

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).expect("static doctor report")
        );
    } else {
        println!("ezharness {} doctor", report.ezharness_version);
        if let Some(id) = report.release_id {
            println!("Release  {id}");
        }
        for (label, path) in locations {
            // Only what could steer the terminal: a Windows path's `\` stays one.
            let shown: String = path.display().to_string().chars().map(|c| if c.is_control() { c.escape_debug().to_string() } else { c.to_string() }).collect();
            println!("{label}  {shown}");
        }
        for check in &report.checks {
            println!("{:8} {:19} {}", check.status, check.name, check.detail);
        }
    }
    if report.checks.iter().any(|c| c.status == "error") {
        2
    } else {
        0
    }
}

fn check_model(mut cfg: config::AiConfig, model_override: Option<&str>, report: &mut Report) {
    if let Some(model) = model_override {
        cfg.model = model.to_owned();
    }
    cfg.timeout_secs = cfg.timeout_secs.min(15);
    let result = if cfg.model.trim().is_empty() {
        ("error", "Set EZHARNESS_MODEL before checking the provider.")
    } else {
        // Use a fixed question. Provider replies and errors can contain private data.
        match crate::llm::ask(&cfg, "This is an endpoint check.", "Reply with OK.") {
            Ok(reply) if !reply.trim().is_empty() => ("ok", "The provider returned a model reply."),
            Err(error) if error.starts_with("HTTP 401:") || error.starts_with("HTTP 403:") => (
                "error",
                "The provider denied access. Check the API key and model permissions.",
            ),
            Err(error) if error.starts_with("HTTP 404:") => (
                "error",
                "The provider could not find the requested route or model. Check the base URL and model ID.",
            ),
            Err(error) if error.starts_with("HTTP 429:") => (
                "error",
                "The provider limited the request. Check your quota and try again.",
            ),
            _ => (
                "error",
                "The provider did not return a model reply. Check the connection and model settings.",
            ),
        }
    };
    report.add("model_connection", result.0, result.1);
}

/// An ezllm gateway tells ezharness about its models; say whether this one
/// does, and whether the models chosen are ones it lists.
fn check_ezllm(mut cfg: config::AiConfig, model_override: Option<&str>, checker: Option<&str>, report: &mut Report) {
    use crate::llm::ezllm;
    if let Some(model) = model_override {
        cfg.model = model.to_owned();
    }
    let Some(ez) = ezllm::found(&cfg) else {
        report.add("ezllm", "ok", "The endpoint is not ezllm 2.7 or newer, so ezharness uses its own settings.");
        return;
    };
    if !ez.cards.contains_key(&cfg.model) {
        report.add("ezllm", "warning", "ezllm doesn't list the model for this API key. Check the model ID and the key's allowed models.");
        return;
    }
    report.add("ezllm", "ok", "The endpoint is ezllm: ezharness uses its model details, request ids and costs.");
    if let Some(checker) = checker.map(str::trim).filter(|c| !c.is_empty())
        && ez.cards.get(checker).is_some_and(|c| c.bridge)
    {
        report.add("ezllm_checker", "warning", "The safety check model runs on a subscription bridge, which is slow to start. Pick one that answers quickly.");
    }
}

fn collect(
    args: &Args,
    root: &Path,
    loaded: &config::Loaded,
    report: &mut Report,
    locations: &mut Vec<(&'static str, PathBuf)>,
) {
    let paths = Paths::new(loaded.settings.home.clone(), root.into());
    report.check(
        "config",
        loaded.notices.is_empty(),
        "Configuration loaded.",
        "Some workspace settings were ignored. See docs/environment.md.",
    );
    let model = args.model.as_deref().unwrap_or(&loaded.ai.model);
    if model.trim().is_empty() {
        report.add("model", "error", "Set EZHARNESS_MODEL in the .env file in your profile folder.");
    } else {
        report.add("model", "ok", "Model name configured.");
    }
    report.check(
        "api_key",
        !loaded.ai.api_key.trim().is_empty(),
        "API key configured.",
        "No API key configured. Local endpoints may allow this.",
    );
    if args.doctor_check_model {
        check_model(loaded.ai.clone(), args.model.as_deref(), report);
        check_ezllm(loaded.ai.clone(), args.model.as_deref(), loaded.settings.checker_model.as_deref(), report);
    }
    locations.push(("Profile", paths.home.clone()));

    let (enabled, notices) = plugins::inspect_enabled(&paths.home, root);
    report.check(
        "plugins",
        notices.is_empty(),
        "Plugin approvals match installed files.",
        "Some plugins would not load. Run ezharness plugins list.",
    );
    let settings = &loaded.settings;
    let pref = args.sandbox.unwrap_or(settings.sandbox);
    let mut unusable = vec![];
    let folders = crate::sandbox::Folders::new(&settings.sandbox_folders, &mut unusable);
    if !unusable.is_empty() {
        report.check("folders", false, "", "Some folders in EZHARNESS_SANDBOX can't be used. Start ezharness to see which.");
    }
    let readable = enabled
        .iter()
        .filter(|p| !p.skills.is_empty() || !p.commands.is_empty())
        .map(|p| p.dir.clone())
        .chain([paths.skills_global()])
        .collect::<Vec<_>>();
    let sandbox = Sandbox::inspect(
        pref,
        root,
        &paths.tool_cache(),
        &readable,
        &folders.0,
        settings.sandbox_net,
    );
    let (status, detail) = match sandbox.backend {
        Backend::Bwrap if !settings.sandbox_net => ("ok", "Bubblewrap, shell network disabled."),
        Backend::Bwrap => ("ok", "Bubblewrap. Commands ask before they use a new site."),
        Backend::Landlock if pref == config::SandboxPref::Landlock => (
            "ok",
            "Landlock filesystem confinement. Shell network is available.",
        ),
        Backend::Landlock if !on_path("bwrap") => (
            "warning",
            "Bubblewrap isn't installed, so the weaker Landlock is used: commands use any site without asking, and plugin tools don't work. See docs/install.md#the-sandbox.",
        ),
        Backend::Landlock => (
            "warning",
            "Bubblewrap doesn't start, so the weaker Landlock is used: commands use any site without asking, and plugin tools don't work. See docs/install.md#the-sandbox.",
        ),
        Backend::Off if pref == config::SandboxPref::Off => {
            ("warning", "Sandbox disabled in configuration.")
        }
        Backend::Off if pref == config::SandboxPref::Auto => (
            "warning",
            "No sandbox available. Shell auto mode asks before executing.",
        ),
        Backend::Off => ("error", "The requested sandbox backend is unavailable."),
    };
    report.add("sandbox", status, detail);

    let wanted = gateway::connector_setting(args.connector.clone());
    if let Some(name) = wanted
        .as_ref()
        .and_then(|p| p.to_str())
        .and_then(|s| s.strip_prefix("plugin:"))
    {
        report.check(
            "connector",
            sandbox.backend == Backend::Bwrap
                && enabled
                    .iter()
                    .any(|p| p.name == name && p.connector.is_some()),
            "Approved connector plugin found. Its protocol is checked when it connects.",
            "A connector plugin needs approval and Bubblewrap.",
        );
    } else {
        match gateway::find_connector(wanted) {
            Ok(exe) if executable(&exe) => {
                locations.push(("Connector", exe));
                report.add(
                    "connector",
                    "ok",
                    "Executable found. Its protocol is checked when it connects.",
                );
            }
            _ => report.add(
                "connector",
                "warning",
                "Matrix executable missing or not executable. Optional for terminal use.",
            ),
        }
        let allow =
            gateway::parse_allow(&std::env::var("EZHARNESS_GATEWAY_ALLOW").unwrap_or_default());
        report.check(
            "matrix_allowlist",
            !allow.is_empty() && allow.iter().all(|a| gateway::valid_user_id(a)),
            "Matrix allowlist configured.",
            "For Matrix use, configure full Matrix IDs in EZHARNESS_GATEWAY_ALLOW.",
        );
        report.check(
            "matrix_login",
            paths.home.join("connectors/matrix/session.json").is_file(),
            "Matrix login file present.",
            "For Matrix use, run ezharness-matrix login.",
        );
    }

    match native_memory::matrix_link(&paths) {
        Ok(Some(_)) => report.add(
            "memory_matrix_link",
            "ok",
            "Owner link configured. Confirm it with !memory status in the verified direct chat.",
        ),
        Ok(None) => report.add(
            "memory_matrix_link",
            "optional",
            "No owner link. Terminal memory works independently.",
        ),
        Err(_) => report.add(
            "memory_matrix_link",
            "warning",
            "Owner link is unreadable or invalid. Review memory link-matrix setup.",
        ),
    }
    let state = match std::fs::symlink_metadata(native_memory::path(&paths)) {
        Ok(meta) if meta.is_file() => ("ok", "Archive file present."),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            ("optional", "Archive will be created on first use.")
        }
        _ => (
            "warning",
            "Archive is inaccessible or is not a regular file.",
        ),
    };
    report.add("memory", state.0, state.1);
    report.add("memory_search", "ok", native_memory::search_mode(&paths));
    report.add(
        "memory_learning",
        "ok",
        native_memory::learning_mode(&paths, loaded.ai.memory_learn),
    );

    match voice::Choice::read(&paths.home) {
        Ok(choice) if choice.app.is_none() && choice.speaker.is_none() => report.add(
            "voice",
            "optional",
            "Off. Choose an app with ezharness voice.",
        ),
        Ok(choice) => {
            for (label, app, transcribe) in [
                ("transcription", choice.app.as_deref(), true),
                ("speech", choice.speaker.as_deref(), false),
            ] {
                let Some(app) = app else { continue };
                let needs = choice.needs(Some(app));
                let files_ok = [needs.program, needs.model]
                    .iter()
                    .flatten()
                    .all(|p| voice::locate(p, &paths.home, Some(root)).is_ok());
                let approved = enabled.iter().any(|p| {
                    p.name == app
                        && if transcribe {
                            p.transcriber.is_some()
                        } else {
                            p.speaker.is_some()
                        }
                });
                report.check(label, approved && files_ok && sandbox.backend == Backend::Bwrap && loaded.ai.run_commands,
                    "Selected app and configured paths available.", "Check approval, external files, shell settings and Bubblewrap with ezharness voice.");
            }
        }
        Err(_) => report.add(
            "voice",
            "warning",
            "Voice configuration could not be read. Run ezharness voice.",
        ),
    }
    let (status, detail) = backup(&paths.home);
    report.add("backup", status, detail);
    for command in ["python3", "ffmpeg", "gs", "tesseract"] {
        let present = on_path(command);
        let status = if present { "ok" } else { "optional" };
        let detail = if present {
            "Found on PATH."
        } else {
            "Missing on PATH. Needed only by features that use it."
        };
        report.add(command, status, detail);
    }
}

/// How the nightly backup is doing. It writes down when the last one worked.
fn backup(home: &Path) -> (&'static str, &'static str) {
    let dir = home.join("backup");
    if !dir.join("settings.json").exists() {
        return ("optional", "Off. See docs/recovery.md.");
    }
    let last = std::fs::read_to_string(dir.join("last.json")).ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()).and_then(|v| v["time"].as_i64());
    match last {
        Some(t) if crate::jobs::now().saturating_sub(t) <= 2 * 86_400 => ("ok", "The last one is less than two days old."),
        Some(_) => ("warning", "The last one is more than two days old. Run ~/.ezharness/backup/backup run to see why."),
        None => ("warning", "None has worked yet. Run ~/.ezharness/backup/backup run to see why."),
    }
}

fn on_path(program: &str) -> bool {
    let file = format!("{program}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).any(|p| executable(&p.join(&file)))
}

fn executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
