//! Tiny read-only git helpers for the header and the system prompt.
//!
//! A repo's config can name programs for git to run (filters, fsmonitor, …),
//! and the agent may have created the repo. So git runs in the same sandbox
//! as the agent's commands, without the API keys, and without any network.
use crate::rt::Runtime;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

fn run(rt: &Runtime, script: &str, place: &Path, limit: Duration) -> Option<crate::shell::ShellOutput> {
    let cmd = rt.sandbox.offline_command(script, place, true);
    crate::shell::run_asking(cmd, &rt.child_env, limit, &AtomicBool::new(false), |_| {}, || {}).ok()
}

/// `args` goes to the shell as is, so it must never hold anything variable
/// that needs quoting.
fn git(rt: &Runtime, args: &str) -> Option<String> {
    let script = format!("exec git --no-optional-locks -c core.quotepath=off -c color.ui=never -c core.fsmonitor=false {args} 2>/dev/null");
    let out = run(rt, &script, &rt.paths.root, Duration::from_secs(15))?;
    out.ok().then(|| out.text.trim_end().to_string())
}

/// The files in commits that no remote has yet, or `None` if that can't be said.
pub fn unpushed(rt: &Runtime, place: &Path) -> Option<Vec<String>> {
    let script = "set -o pipefail; git --no-optional-locks -c core.quotepath=off -c color.ui=never -c core.fsmonitor=false log --branches --tags HEAD --not --remotes -m --name-only --format= 2>/dev/null | LC_ALL=C sort -u | head -c 200000";
    let out = run(rt, script, place, Duration::from_secs(20))?;
    (out.ok() && out.dropped == 0).then(|| out.text.lines().filter(|l| !l.is_empty()).map(str::to_string).collect())
}

pub fn is_repo(rt: &Runtime) -> bool {
    git(rt, "rev-parse --is-inside-work-tree").is_some_and(|s| s == "true")
}

pub fn branch(rt: &Runtime) -> Option<String> {
    git(rt, "symbolic-ref --short -q HEAD").or_else(|| git(rt, "rev-parse --short HEAD")).filter(|s| !s.is_empty())
}

/// Number of changed/untracked paths.
pub fn dirty(rt: &Runtime) -> usize {
    git(rt, "status --porcelain").map(|s| s.lines().count()).unwrap_or(0)
}

pub fn diff_stat(rt: &Runtime) -> Option<String> {
    let staged = git(rt, "diff --stat --cached").unwrap_or_default();
    let unstaged = git(rt, "diff --stat").unwrap_or_default();
    let untracked = git(rt, "ls-files --others --exclude-standard").unwrap_or_default();
    let mut s = String::new();
    if !staged.is_empty() {
        s.push_str("staged:\n");
        s.push_str(&staged);
        s.push('\n');
    }
    if !unstaged.is_empty() {
        s.push_str("unstaged:\n");
        s.push_str(&unstaged);
        s.push('\n');
    }
    if !untracked.is_empty() {
        let n = untracked.lines().count();
        s.push_str(&format!("untracked ({n}):\n"));
        for l in untracked.lines().take(20) {
            s.push_str("  ");
            s.push_str(l);
            s.push('\n');
        }
        if n > 20 {
            s.push_str(&format!("  … {} more\n", n - 20));
        }
    }
    Some(s)
}

pub fn recent_commits(rt: &Runtime, n: usize) -> Option<String> {
    git(rt, &format!("log --oneline --no-decorate -n{n}")).filter(|s| !s.is_empty())
}

/// Unified diff of uncommitted changes (staged and unstaged) against HEAD.
pub fn diff(rt: &Runtime) -> Option<String> {
    git(rt, "diff HEAD --no-ext-diff -U2").or_else(|| git(rt, "diff --no-ext-diff -U2"))
}
