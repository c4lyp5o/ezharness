//! Custom commands: a Markdown file whose text is sent as a message when the
//! user types its name: `/standup` in the terminal and with `--print`,
//! `!standup` in chat. From `~/.ezharness/commands/` and from plugins.
//! Built-in commands always win, then the user's own.
use crate::paths::Paths;
use crate::rt::Runtime;
use crate::skills;
use std::path::Path;

const MAX_BYTES: u64 = 64 << 10;

pub struct Command {
    pub name: String,
    pub description: String,
    body: String,
}

/// The commands in `dir`: `<name>.md`, optionally with frontmatter. Or the one
/// in a file.
pub fn scan(dir: &Path) -> Vec<Command> {
    let mut out = vec![];
    let paths = if dir.is_file() { vec![dir.to_path_buf()] } else { std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect() };
    for path in paths {
        let Some(name) = path.file_stem().and_then(|n| n.to_str()).filter(|n| skills::slug(n) == *n && !n.is_empty()) else { continue };
        if path.extension().is_none_or(|x| x != "md") || !std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= MAX_BYTES) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let (_, description, body) = skills::parse_frontmatter(&text);
        let body = body.trim().to_string();
        if body.is_empty() {
            continue;
        }
        let description = description.unwrap_or_else(|| body.lines().next().unwrap_or("").trim_start_matches('#').trim().to_string());
        out.push(Command { name: name.into(), description: crate::session::clip(&description.replace(|c: char| c.is_control(), " "), 80), body });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn folder(p: &Paths) -> std::path::PathBuf {
    p.home.join("commands")
}

pub fn list(rt: &Runtime) -> Vec<Command> {
    let mut all = scan(&folder(&rt.paths));
    for (p, dir) in rt.plugins.current().iter().flat_map(|p| p.commands.iter().map(move |d| (p, d))) {
        for mut c in scan(dir) {
            c.body = crate::plugins::fill_in_paths(&c.body, &p.dir, &p.dir);
            if !all.iter().any(|o| o.name == c.name) {
                all.push(c);
            }
        }
    }
    all
}

/// If `text` is a custom command, starting with one of `marks`: its message.
pub fn expand(rt: &Runtime, text: &str, marks: &[char]) -> Option<String> {
    let rest = text.trim().strip_prefix(marks)?;
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    // So that a plugin's commands work right after it's added.
    rt.plugins.sync();
    let c = list(rt).into_iter().find(|c| c.name == name)?;
    Some(fill(&c.body, args.trim()))
}

/// Is `/name …` one of them?
pub fn exists(rt: &Runtime, text: &str) -> bool {
    expand(rt, text, &['/']).is_some()
}

fn fill(body: &str, args: &str) -> String {
    if body.contains("$ARGUMENTS") {
        body.replace("$ARGUMENTS", args)
    } else if args.is_empty() {
        body.to_string()
    } else {
        format!("{body}\n\n{args}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_becomes_its_message() {
        let (rt, _, base) = crate::tools::tests::test_rt("commands");
        let dir = folder(&rt.paths);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("standup.md"), "---\ndescription: What I did\nallowed-tools: Bash\n---\nSummarize the work on $ARGUMENTS.\n").unwrap();
        std::fs::write(dir.join("tidy.md"), "# Tidy up\n\nSort the notes.\n").unwrap();
        for (bad, text) in [("empty.md", "---\ndescription: x\n---\n"), ("notes.txt", "x"), ("Bad Name.md", "x")] {
            std::fs::write(dir.join(bad), text).unwrap();
        }
        let all: Vec<(String, String)> = list(&rt).into_iter().map(|c| (c.name, c.description)).collect();
        assert_eq!(all, [("standup".into(), "What I did".into()), ("tidy".into(), "Tidy up".into())]);
        assert_eq!(expand(&rt, "/standup ezharness today", &['/']).as_deref(), Some("Summarize the work on ezharness today."));
        assert_eq!(expand(&rt, "!tidy by date", &['!', '/']).as_deref(), Some("# Tidy up\n\nSort the notes.\n\nby date"));
        for not in ["!standup", "standup", "/stand", "/usr/bin/env", "/", ""] {
            assert_eq!(expand(&rt, not, &['/']), None, "{not}");
        }
        let _ = std::fs::remove_dir_all(base);
    }
}
