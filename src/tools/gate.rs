//! The walls around the tools: every approval goes through `ask`, every
//! change and command through `gate`, and every path from the agent through
//! `resolve`. Kept apart so they can be read, and audited, on their own.

use super::*;

pub(super) enum Action<'a> {
    Write { path: &'a Path, rel: &'a str, diff: &'a [DiffLine], creating: bool },
    Shell { command: &'a str, a: &'a shell::Assessment },
    /// A command outside the sandbox, and where.
    Outside { command: &'a str, place: &'a Path, a: &'a shell::Assessment },
    /// `what` it can reach, for people. `beyond`: it can change things we can't
    /// see, like an online account.
    Plugin { id: &'a str, hash: &'a str, what: String, input: &'a Value, mcp: bool, writes: bool, beyond: bool, destructive: bool },
}

pub(super) fn gate(ctx: &ToolCtx, action: Action) -> Result<(), String> {
    if ctx.ctl.full_access() {
        return Ok(());
    }
    let mode = ctx.ctl.mode();
    match action {
        Action::Write { path, rel, diff, creating } => {
            let in_scratch = path.starts_with(ctx.rt.paths.scratch());
            // With the home folder as the workspace, ezharness's own settings are in reach.
            let own = ctx.rt.paths.is_own(path);
            let secret = own || is_secret_path(path);
            if mode == Mode::Plan && !in_scratch {
                return Err("refused: plan mode is read-only (only your scratchpad is writable). Put the change in your plan, and show it with exit_plan when it's ready.".into());
            }
            let must_ask = !in_scratch && (secret || mode == Mode::Ask);
            if !must_ask || (!secret && ctx.ctl.granted("edit")) {
                return Ok(());
            }
            let rule = if own { Rule::Never("it's one of ezharness's own files".into()) } else { Rule::Allowed("it looks like a secret file".into()) };
            ask(
                ctx,
                Deed::other("change a file", rel, rule),
                if creating { "Create this file?" } else { "Apply this edit?" },
                rel.to_string(),
                if own { "it's one of ezharness's own files".into() } else if secret { "it looks like a secret file".into() } else { "ask mode".into() },
                diff.to_vec(),
                (!secret).then(|| ("edit".to_string(), "always allow edits this session".to_string())),
                (!secret).then(|| ("edit".to_string(), "all edits until I'm done".to_string())),
            )
        }
        // Every time, as it can do all that the user can.
        Action::Outside { command, place, a } => {
            let mut why = "it can read and change anything you can".to_string();
            if let Some(d) = a.danger.as_ref().filter(|d| *d != shell::CONTAINERS) {
                why.push_str(&format!("; {d}"));
            }
            // Only a plain Docker command, as `s` covers all of those.
            let turn = a.grant_program.as_ref().filter(|_| mode != Mode::Plan && a.danger.as_deref() == Some(shell::CONTAINERS))
                .map(|p| (format!("outside:{p}"), format!("all plain `{p}` commands until I'm done")));
            let deed = Deed::outside(ctx, command, place, a.danger.as_deref());
            let scripts = deed.scripts();
            let admin = shell::admin_command(command) || deed.is_admin() || scripts.iter().any(|(_, text)| shell::admin_script(text));
            if !admin && turn.as_ref().is_some_and(|(key, _)| ctx.ctl.granted(key)) {
                return Ok(());
            }
            let body = if place == ctx.rt.paths.root { command.to_string() } else { format!("{command}\n(in {})", place.display()) };
            if let Some(w) = deed.caution().filter(|w| !why.contains(*w)) {
                why.push_str(&format!("; {w}"));
            }
            let mut body = body;
            for (file, text) in &scripts {
                body.push_str(&format!("\n\n{}:\n{}", file.display(), text.trim_end()));
            }
            if admin {
                let deed = deed.before_the_owner();
                // A prompt can't always show all of a script, so the check reads it first.
                if !scripts.is_empty() && mode != Mode::Plan && ctx.ctl.unattended() && !ctx.ctl.full_access() && !ctx.cfg.scheduled_research {
                    journal::asking(ctx, true);
                    checker::decide(ctx, &deed)?;
                }
                ask(ctx, deed, Prompt::Admin, body, format!("Outside the sandbox. {why}"), vec![], None, None)?;
            } else {
                ask(ctx, deed, "Run this outside the sandbox?", body, why, vec![], None, turn)?;
            }
            checker::unchanged(&scripts)
        }
        Action::Shell { command, a } => {
            if shell::admin_command(command) {
                let why = "privileged command, this invocation only";
                return ask(ctx, Deed::inside(ctx, command, why), Prompt::Admin, command.into(), why.into(), vec![], None, None);
            }
            if let Some(d) = &a.danger {
                // For the same program and the same risk.
                let turn = a.grant_program.as_ref().filter(|_| mode != Mode::Plan)
                    .map(|p| (format!("risky:{p}:{d}"), format!("all plain `{p}` commands like this until I'm done")));
                if turn.as_ref().is_some_and(|(key, _)| ctx.ctl.granted(key)) {
                    return Ok(());
                }
                return ask(ctx, Deed::inside(ctx, command, d), "Run this risky command?", command.to_string(), d.clone(), vec![], None, turn);
            }
            if a.read_only {
                return Ok(());
            }
            let same = |c: &Value| c["name"] == "shell" && s(&c["args"], "command").is_some_and(|x| x.trim() == command);
            if was_cut_off(ctx, same) && !verify::is_check(ctx.rt, ctx.ctl, command) {
                ask(ctx, Deed::inside(ctx, command, CUT_OFF), "Run this again?", command.to_string(), CUT_OFF.into(), vec![], None, None)?;
                lock(&ctx.ctl.cut_off).retain(|c| !same(c));
                return Ok(());
            }
            let always = a.grant_program.as_deref().filter(|_| mode != Mode::Plan)
                .map(|program| (format!("shell:{program}"), format!("always allow `{program}` this session")));
            let reason = match mode {
                Mode::Plan => "plan mode is read-only, and this command may change things",
                Mode::Auto if ctx.rt.sandbox.active() => return Ok(()),
                _ if always.as_ref().is_some_and(|(key, _)| ctx.ctl.granted(key)) => return Ok(()),
                Mode::Auto => "no OS sandbox is available here",
                Mode::Ask => "ask mode",
            };
            let turn = always.as_ref().map(|(key, _)| (key.clone(), format!("all plain `{}` commands until I'm done", key.trim_start_matches("shell:"))));
            ask(ctx, Deed::inside(ctx, command, reason), "Run this command?", command.to_string(), reason.into(), vec![], always, turn)
        }
        // The user approved it with what it can reach, so in auto mode it just runs.
        Action::Plugin { id, hash, what, input, mcp, writes, beyond, destructive } => {
            // With the hash: an updated plugin asks again.
            let key = format!("plugin:{id}:{hash}");
            let same = |c: &Value| c["name"] == "plugin" && s(&c["args"], "tool").is_some_and(|x| x.trim() == id) && plugin_input(&c["args"]["input"], &Value::Null, "") == Ok(Some(input.clone()));
            let again = was_cut_off(ctx, same);
            let reason = match mode {
                Mode::Plan if writes => return Err("refused: plan mode is read-only, and this can change files. Put the change in your plan, and show it with exit_plan when it's ready.".into()),
                _ if again => CUT_OFF,
                Mode::Plan if beyond => "plan mode is read-only, and this may change things elsewhere",
                _ if ctx.ctl.granted(&key) => return Ok(()),
                Mode::Ask => "ask mode",
                Mode::Auto if destructive => "the server says this can delete or overwrite things",
                _ => return Ok(()),
            };
            let text = serde_json::to_string_pretty(input).unwrap_or_default();
            let turn = (mode != Mode::Plan && !again).then(|| (key.clone(), format!("`{id}` until I'm done")));
            let always = turn.is_some().then(|| (key, format!("always allow `{id}` this session")));
            let title = if again { "Run this again?" } else if mcp { "Use this MCP server?" } else { "Run this plugin tool?" };
            ask(ctx, Deed::plugin(id, &what, input, reason), title, format!("{id}\n{what}\n{text}"), reason.into(), vec![], always, turn)?;
            lock(&ctx.ctl.cut_off).retain(|c| !same(c));
            Ok(())
        }
    }
}

const CUT_OFF: &str = "ezharness was stopped while this ran, so it may have done its work already";

/// Might this have happened already, in a turn that was cut off?
fn was_cut_off(ctx: &ToolCtx, same: impl Fn(&Value) -> bool) -> bool {
    lock(&ctx.ctl.cut_off).iter().any(same)
}

// Approval policy must not depend on the wording of a prompt.
pub(crate) enum Prompt<'a> {
    Ordinary(&'a str),
    Admin,
}

impl<'a> From<&'a str> for Prompt<'a> {
    fn from(title: &'a str) -> Self { Self::Ordinary(title) }
}

/// In auto mode the safety checker can answer ordinary prompts for the owner.
/// An admin prompt always goes to whoever answers approvals here: the person at
/// the terminal, browser or chat, or `--yes`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ask<'a>(ctx: &ToolCtx, deed: Deed, prompt: impl Into<Prompt<'a>>, body: String, reason: String, diff: Vec<DiffLine>, always: Option<(String, String)>, turn: Option<(String, String)>) -> Result<(), String> {
    if ctx.cfg.scheduled_research {
        ctx.ctl.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        return Err("scheduled jobs stop when approval is needed".into());
    }
    if ctx.ctl.full_access() {
        return Ok(());
    }
    let (title, admin) = match prompt.into() {
        Prompt::Admin => (ADMIN, true),
        Prompt::Ordinary(title) => (title, false),
    };
    let epoch = || ctx.ctl.admin_epoch.load(std::sync::atomic::Ordering::SeqCst);
    let audience = || lock(&ctx.ctl.audience).clone();
    let (before, readers) = (epoch(), audience());
    if admin && ctx.ctl.mode() == Mode::Plan {
        return Err("refused: plan mode is read-only, and this needs admin approval. Put it in your plan, and show it with exit_plan when it's ready.".into());
    }
    if !admin && ctx.ctl.unattended() {
        // Until there's an answer, it didn't run.
        journal::asking(ctx, true);
        checker::decide(ctx, &deed)?;
        journal::asking(ctx, false);
        return Ok(());
    }
    let (rtx, rrx) = mpsc::channel();
    let (key, turn_key) = (always.as_ref().map(|(k, _)| k.clone()), turn.as_ref().map(|(k, _)| k.clone()));
    let approval = Approval { title: title.to_string(), body, reason, diff, always: always.map(|(_, l)| l), turn: turn.map(|(_, l)| l), reply: rtx };
    journal::asking(ctx, true);
    if ctx.tx.send(Ev::Ask(approval)).is_err() {
        return Err("not run: nobody is there to approve it".into());
    }
    let decision = loop {
        match rrx.recv_timeout(Duration::from_millis(100)) {
            Ok(d) => break d,
            Err(RecvTimeoutError::Timeout) if !ctx.ctl.cancelled() => {}
            Err(_) => return Err("not run: cancelled".into()),
        }
    };
    // A no is a no, whatever has changed since.
    if admin && !matches!(decision, Decision::No(_)) && (ctx.ctl.cancelled() || epoch() != before || audience() != readers || ctx.ctl.mode() == Mode::Plan
        || matches!(decision, Decision::Turn) || (matches!(decision, Decision::Always) && key.is_none())) {
        return Err("Invalid or expired admin approval".into());
    }
    if !matches!(decision, Decision::No(_)) {
        journal::asking(ctx, false);
    }
    match decision {
        Decision::Yes => Ok(()),
        Decision::Turn => {
            if let Some(k) = turn_key {
                lock(&ctx.ctl.turn).insert(k);
            }
            Ok(())
        }
        Decision::Always => {
            if let Some(k) = key {
                let mut grants = lock(&ctx.ctl.always);
                if admin && epoch() != before { return Err("Admin approval revoked".into()) }
                grants.insert(k);
            }
            Ok(())
        }
        Decision::No(note) => Err(match note.filter(|n| !n.trim().is_empty()) {
            Some(n) => format!("the user declined, saying: {n}"),
            None => "the user declined. Don't retry it another way; carry on without it, or ask what they'd prefer.".into(),
        }),
    }
}

/// Is it the owner's, and can someone else read along?
pub(super) fn hidden(ctx: &ToolCtx, path: &Path) -> bool {
    ctx.rt.jail.hides(path, ctx.ctl.for_owner(), &lock(&ctx.ctl.session_id))
}

/// A path from the agent, inside the workspace unless the owner gave full access.
pub(super) fn resolve(ctx: &ToolCtx, path: &str) -> Result<std::path::PathBuf, String> {
    if ctx.ctl.full_access() {
        return ctx.rt.jail.locate(path);
    }
    let full = ctx.rt.jail.resolve(path)?;
    if hidden(ctx, &full) {
        return Err(format!("{path}: that's private"));
    }
    Ok(full)
}
