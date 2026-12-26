//! Skills: procedural memory. Each skill is a folder with a `SKILL.md`
//! (YAML-ish frontmatter with `name` and `description`, then Markdown),
//! the same shape as agentskills.io / Claude skills, so they are portable.
//!
//! Project skills (`.ezharness/skills/`) win over global ones
//! (`~/.ezharness/skills/`) with the same name, and both win over skills that
//! come with a plugin. None are listed in the system prompt, however many
//! there are: the agent searches them, and loads a skill's body on demand.
use crate::paths::{write_atomic, Paths};
use std::path::{Path, PathBuf};

pub const BODY_MAX: usize = 24_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Project,
    Global,
    /// Comes with a plugin: read-only.
    Plugin,
}

impl Scope {
    pub fn parse(s: &str) -> Option<Scope> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "project" | "workspace" | "local" => Some(Scope::Project),
            "global" | "user" | "home" => Some(Scope::Global),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Scope::Project => "project",
            Scope::Global => "global",
            Scope::Plugin => "plugin",
        }
    }
}

#[derive(Clone, Debug)]
pub struct SkillMeta {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub scope: Scope,
}

impl SkillMeta {
    /// How a search shows it. Other people's descriptions can be long; the
    /// start says what a skill is for.
    pub fn line(&self) -> String {
        let max = if self.scope == Scope::Plugin { 300 } else { usize::MAX };
        format!("- {} [{}]: {}\n", self.name, self.scope.label(), crate::session::clip(&self.description, max))
    }
}

/// (name, description, body) from a SKILL.md.
pub fn parse_frontmatter(text: &str) -> (Option<String>, Option<String>, String) {
    let t = text.trim_start_matches('\u{feff}');
    let Some(rest) = t.strip_prefix("---") else { return (None, None, t.to_string()) };
    let Some(end) = rest.find("\n---") else { return (None, None, t.to_string()) };
    let front = &rest[..end];
    let body = rest[end + 4..].trim_start_matches(['-']).trim_start_matches('\n').to_string();
    let mut name = None;
    let mut desc = None;
    let unquote = |v: &str| v.trim().trim_matches('"').trim_matches('\'').to_string();
    let mut lines = front.lines().peekable();
    while let Some(l) = lines.next() {
        if let Some(v) = l.strip_prefix("name:") {
            name = Some(unquote(v));
        } else if let Some(v) = l.strip_prefix("description:") {
            // A block (`|`, `>`), or text that goes on in indented lines.
            let v = v.trim();
            let mut acc = vec![if matches!(v, "|" | ">" | ">-" | "|-") { "" } else { v }];
            while let Some(n) = lines.next_if(|n| n.starts_with([' ', '\t'])) {
                acc.push(n.trim());
            }
            desc = Some(unquote(acc.join(" ").trim()));
        }
    }
    (name.filter(|n| !n.is_empty()), desc.filter(|d| !d.is_empty()), body)
}

/// Lowercase kebab-case, `[a-z0-9-]`, at most 64 chars.
pub fn slug(name: &str) -> String {
    let mut s = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c.to_ascii_lowercase());
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
    }
    let s = s.trim_end_matches('-').to_string();
    s.chars().take(64).collect::<String>().trim_end_matches('-').to_string()
}

/// The skills in `dir`.
pub fn scan(dir: &Path, scope: Scope) -> Vec<SkillMeta> {
    let mut out = Vec::new();
    // A plugin may name the folder of a single skill.
    let own = (scope == Scope::Plugin).then(|| dir.to_path_buf());
    for folder in own.into_iter().chain(std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path())) {
        let path = folder.join("SKILL.md");
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let (name, desc, body) = parse_frontmatter(&text);
        let name = name.unwrap_or_else(|| folder.file_name().unwrap_or_default().to_string_lossy().into_owned());
        let description = desc.unwrap_or_else(|| body.lines().find(|l| !l.trim().is_empty() && !l.starts_with('#')).unwrap_or("").chars().take(160).collect());
        out.push(SkillMeta { name, description, path, scope });
    }
    out
}

pub fn list(p: &Paths) -> Vec<SkillMeta> {
    let mut all = scan(&p.skills_project(), Scope::Project);
    let mut taken: std::collections::HashSet<String> = all.iter().map(|s| slug(&s.name)).collect();
    let plugins = p.plugin_skills.iter().flat_map(|d| scan(d, Scope::Plugin));
    for g in scan(&p.skills_global(), Scope::Global).into_iter().chain(plugins) {
        if taken.insert(slug(&g.name)) {
            all.push(g);
        }
    }
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

/// Skills that match a query, best first, each with the line of its body
/// that matches most. A word in the name counts most, then in the
/// description, then in the body; a word that most skills have says little.
/// A word of the query matches the start of a word, so `test` finds `tests`.
pub fn search(p: &Paths, query: &str, most: usize) -> Vec<(SkillMeta, Option<String>)> {
    let terms = crate::native_memory::terms(query);
    if terms.is_empty() {
        return vec![];
    }
    let count = |words: &[String], term: &str| words.iter().filter(|w| w.starts_with(term)).count();
    let skills: Vec<(SkillMeta, String, [Vec<String>; 3])> = list(p)
        .into_iter()
        .map(|s| {
            let body = std::fs::read_to_string(&s.path).map(|t| parse_frontmatter(&t).2).unwrap_or_default();
            let found = [words(&s.name), words(&s.description), words(&body)];
            (s, body, found)
        })
        .collect();
    let all = skills.len() as f64;
    let weight: Vec<f64> = terms
        .iter()
        .map(|t| {
            let with = skills.iter().filter(|(_, _, w)| w.iter().any(|w| count(w, t) > 0)).count();
            ((all + 1.) / (with as f64 + 0.5)).ln().max(0.01)
        })
        .collect();
    let mut found: Vec<(f64, SkillMeta, String)> = skills
        .into_iter()
        .filter_map(|(s, body, [name, about, text])| {
            let score: f64 = terms
                .iter()
                .zip(&weight)
                .map(|(t, w)| {
                    let (n, a, b) = (count(&name, t).min(1), count(&about, t).min(1), count(&text, t).min(3));
                    w * (3. * n as f64 + 2. * a as f64 + b as f64 / 3.)
                })
                .sum();
            (score > 0.).then_some((score, s, body))
        })
        .collect();
    found.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    found.truncate(most);
    found
        .into_iter()
        .map(|(_, s, body)| {
            let line = body
                .lines()
                .enumerate()
                .map(|(n, l)| (terms.iter().filter(|t| count(&words(l), t) > 0).count(), n, l))
                .filter(|(hits, ..)| *hits > 0)
                .max_by_key(|(hits, n, _)| (*hits, std::cmp::Reverse(*n)))
                .map(|(_, n, l)| format!("line {}: {}", n + 1, crate::session::clip(l.trim(), 160)));
            (s, line)
        })
        .collect()
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

/// The skills that may fit a message, to show with it: the best three with
/// one of its words in their name or description. A word only in the body
/// is too weak a sign to spend the user's tokens on.
pub fn fitting(p: &Paths, message: &str) -> String {
    let terms = crate::native_memory::terms(message);
    let named = |s: &SkillMeta| {
        let said = words(&format!("{} {}", s.name, s.description));
        terms.iter().any(|t| said.iter().any(|w| w.starts_with(t.as_str())))
    };
    search(p, message, 8).into_iter().map(|(s, _)| s).filter(named).take(3).map(|s| s.line()).collect()
}

fn find(p: &Paths, name: &str) -> Option<SkillMeta> {
    let want = slug(name);
    list(p).into_iter().find(|s| slug(&s.name) == want || s.path.parent().and_then(|d| d.file_name()).is_some_and(|d| d.to_string_lossy() == want))
}

pub fn view(p: &Paths, name: &str) -> Result<String, String> {
    let s = find(p, name).ok_or_else(|| {
        let near: Vec<String> = search(p, &name.replace(['-', '_'], " "), 5).into_iter().map(|(s, _)| s.name).collect();
        match near.is_empty() {
            true => format!("no skill named {name:?}. Search them with action=search"),
            false => format!("no skill named {name:?}. Closest: {}", near.join(", ")),
        }
    })?;
    let mut text = std::fs::read_to_string(&s.path).map_err(|e| e.to_string())?;
    if let (Some(root), Some(own)) = (crate::plugins::root_of(&p.home, &s.path), s.path.parent()) {
        text = crate::plugins::fill_in_paths(&text, &root, own);
    }
    let mut out = format!("[{} skill · {}]\n{text}", s.scope.label(), p.show(&s.path));
    if let Some(dir) = s.path.parent() {
        let extras: Vec<String> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n != "SKILL.md").collect();
        if !extras.is_empty() {
            out.push_str(&format!("\n\nOther files in this skill's folder ({}, read-only: read or run them with the shell): {}", p.show(dir), extras.join(", ")));
        }
    }
    Ok(out)
}

/// Where a skill of this name lives now, if anywhere: saving without a scope
/// changes that one, instead of starting a project copy that hides it.
pub fn scope_of(p: &Paths, name: &str) -> Option<Scope> {
    find(p, name).map(|s| s.scope)
}

/// What a save did.
#[derive(Debug, PartialEq)]
pub enum Saved {
    Created,
    Updated { added: usize, removed: usize },
    Unchanged,
}

/// A skill of this many lines can't lose half of them in one save.
const KEEP_FROM: usize = 15;

pub fn save(p: &Paths, name: &str, description: &str, body: &str, scope: Scope) -> Result<(String, Saved), String> {
    let id = slug(name);
    if id.is_empty() {
        return Err("skill name must contain letters or digits".into());
    }
    let dir = match scope {
        Scope::Project => p.skills_project(),
        Scope::Global => p.skills_global(),
        Scope::Plugin => return Err("a plugin's skills are read-only".into()),
    };
    let path = dir.join(&id).join("SKILL.md");
    // An update may change only the body: the description stays.
    let kept = || std::fs::read_to_string(&path).ok().and_then(|t| parse_frontmatter(&t).1).unwrap_or_default();
    let description = if description.trim().is_empty() { kept() } else { description.to_string() };
    let description = description.trim().replace('\n', " ");
    if description.is_empty() {
        return Err("a skill needs a one-line description saying when to use it".into());
    }
    // Without a name or description, a `---` at the top is only a line across the page.
    let body_only = match parse_frontmatter(body) {
        (None, None, _) => body.to_string(),
        (.., rest) => rest,
    };
    let body = body_only.trim();
    if body.is_empty() {
        return Err("a skill needs a body: the steps, commands and gotchas".into());
    }
    if body.chars().count() > BODY_MAX {
        return Err(format!("skill body is {} chars; keep it under {BODY_MAX}", body.chars().count()));
    }
    let old = std::fs::read_to_string(&path).ok().map(|t| parse_frontmatter(&t));
    let old_body = old.as_ref().map_or("", |(_, _, b)| b.trim());
    if let Some(e) = crate::llm::context::placeholder_in(body, old_body) {
        return Err(e);
    }
    let shown = p.show(&path);
    if let Some((_, old_description, _)) = &old {
        if old_body == body && old_description.as_deref().map(str::trim) == Some(description.as_str()) {
            return Ok((format!("{} skill {id:?} already says exactly this; nothing written ({shown})", scope.label()), Saved::Unchanged));
        }
        let (was, now) = (old_body.lines().count(), body.lines().count());
        if was >= KEEP_FROM && (now * 2 < was || body.len() * 2 < old_body.len()) {
            return Err(format!(
                "refused: this would cut skill {id:?} from {was} to {now} lines. Saving replaces the whole skill, so view it and save it whole with your changes in it. If the user asked for it to be much shorter, delete it first."
            ));
        }
    }
    let desc_yaml = description.replace('"', "'");
    let text = format!("---\nname: {id}\ndescription: \"{desc_yaml}\"\n---\n\n{body}\n");
    write_atomic(&path, text.as_bytes()).map_err(|e| format!("could not write {}: {e}", path.display()))?;
    Ok(match old {
        Some(_) => {
            let (added, removed) = crate::diff::counts(old_body, body);
            (format!("updated {} skill {id:?} ({shown}), +{added} −{removed} lines", scope.label()), Saved::Updated { added, removed })
        }
        None => (format!("created {} skill {id:?} ({shown})", scope.label()), Saved::Created),
    })
}

pub fn delete(p: &Paths, name: &str) -> Result<String, String> {
    let s = find(p, name).ok_or_else(|| format!("no skill named {name:?}"))?;
    if s.scope == Scope::Plugin {
        return Err(format!("skill {:?} comes with a plugin ({}), so it can't be deleted. The user can turn the plugin off with `ezharness plugins disable`", s.name, p.show(&s.path)));
    }
    let dir = s.path.parent().ok_or("bad skill path")?.to_path_buf();
    std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(format!("deleted {} skill {:?}", s.scope.label(), s.name))
}

/// What every request says about skills: whether there are any. A list, or
/// even their number, would change the prompt whenever one is saved.
pub fn prompt_block(p: &Paths) -> String {
    // Without reading them: the first one will do.
    let has = |d: &Path| d.join("SKILL.md").is_file() || std::fs::read_dir(d).into_iter().flatten().flatten().any(|e| e.path().join("SKILL.md").is_file());
    match [p.skills_project(), p.skills_global()].iter().chain(&p.plugin_skills).any(|d| has(d)) {
        true => "You have skills: search them.\n".into(),
        false => "You have no skills yet.\n".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn frontmatter_and_slug() {
        let (n, d, b) = parse_frontmatter("---\nname: my-skill\ndescription: \"Does things\"\n---\n\n# Steps\n1. x\n");
        assert_eq!(n.as_deref(), Some("my-skill"));
        assert_eq!(d.as_deref(), Some("Does things"));
        assert!(b.starts_with("# Steps"));
        let (_, d, _) = parse_frontmatter("---\nname: x\ndescription: >\n  multi\n  line\n---\nbody");
        assert_eq!(d.as_deref(), Some("multi line"));
        let (_, d, _) = parse_frontmatter("---\nname: x\ndescription:\n  Starts here,\n  ends here.\nmetadata:\n  a: b\n---\nbody");
        assert_eq!(d.as_deref(), Some("Starts here, ends here."));
        let (_, d, _) = parse_frontmatter("---\ndescription: \"Wraps\n  around\"\nlicense: MIT\n---\nbody");
        assert_eq!(d.as_deref(), Some("Wraps around"));
        assert_eq!(parse_frontmatter("no front").2, "no front");
        assert_eq!(slug("  Release the Crate!! v2 "), "release-the-crate-v2");
        assert_eq!(slug("---"), "");
    }

    #[test]
    fn save_view_list_delete() {
        let base = std::env::temp_dir().join(format!("ezh-skills-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let p = Paths::new(base.join("home"), base.join("ws"));
        p.ensure().unwrap();
        assert_eq!(prompt_block(&p), "You have no skills yet.\n");
        assert!(save(&p, "Run Tests", "How to run the test suite", "1. cargo test", Scope::Project).unwrap().0.contains("created"));
        save(&p, "run tests", "global copy", "1. other", Scope::Global).unwrap();
        save(&p, "deploy", "Deploy steps", "1. ship", Scope::Global).unwrap();
        let l = list(&p);
        assert_eq!(l.len(), 2, "project skill shadows global with same name");
        assert_eq!(l.iter().find(|s| s.name == "run-tests").unwrap().scope, Scope::Project);
        assert!(view(&p, "run-tests").unwrap().contains("cargo test"));
        assert!(view(&p, "missing").unwrap_err().contains("action=search"));
        assert!(view(&p, "deploy steps").unwrap_err().contains("Closest: deploy"));
        assert_eq!(prompt_block(&p), "You have skills: search them.\n");
        assert!(save(&p, "x", "", "body", Scope::Project).is_err());
        delete(&p, "deploy").unwrap();
        assert_eq!(list(&p).len(), 1);
        // A plugin's skills: listed, shadowed by your own, never deleted.
        let dir = base.join("home/plugins/demo/skills");
        for n in ["run-tests", "forecast"] {
            write_atomic(&dir.join(n).join("SKILL.md"), format!("---\nname: {n}\ndescription: from a plugin\n---\nx\n").as_bytes()).unwrap();
        }
        let p = Paths { plugin_skills: vec![dir.clone()], ..p };
        assert_eq!(list(&p).iter().map(|s| (s.name.as_str(), s.scope)).collect::<Vec<_>>(), [("forecast", Scope::Plugin), ("run-tests", Scope::Project)]);
        assert!(delete(&p, "forecast").unwrap_err().contains("plugin"));
        assert!(dir.join("forecast/SKILL.md").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn among_a_thousand_skills_a_search_finds_the_one() {
        let base = std::env::temp_dir().join(format!("ezh-skills-many-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let p = Paths::new(base.join("home"), base.join("ws"));
        p.ensure().unwrap();
        for i in 0..1000 {
            let body = format!("# Topic {i}\n1. Run the tests first.\n2. Check the start of the log for errors.\n");
            save(&p, &format!("topic {i}"), &format!("How to handle chores of topic {i}"), &body, Scope::Global).unwrap();
        }
        let body = "1. Start the Synapse container.\n2. Run `E2E_CASE=memory ./e2e`.\n3. Remove the container afterwards.";
        save(&p, "matrix e2e test", "Run the end-to-end test of the Matrix gateway", body, Scope::Project).unwrap();
        assert_eq!(list(&p).len(), 1001);
        let started = std::time::Instant::now();
        let found = search(&p, "how do I run the Matrix tests end to end?", 5);
        eprintln!("searched 1001 skills in {:?}", started.elapsed());
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        assert_eq!(found[0].0.name, "matrix-e2e-test");
        // A word only its body has, with the line that has it.
        let found = search(&p, "synapse", 5);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.as_deref(), Some("line 1: 1. Start the Synapse container."));
        // With a message: the skill its words name, though a thousand others have some of them.
        let fit = fitting(&p, "Please run the Matrix e2e tests again");
        assert!(fit.starts_with("- matrix-e2e-test [project]: Run the end-to-end test"), "{fit}");
        assert!(fit.lines().count() <= 3);
        assert_eq!(fitting(&p, "synapse"), "", "only in its body");
        // `art` is in `start`, but not at the start of a word.
        assert!(search(&p, "art", 5).is_empty());
        assert!(search(&p, "the of", 5).is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_line_across_the_page_is_not_a_header() {
        let base = std::env::temp_dir().join(format!("ezh-skill-rule-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("ws")).unwrap();
        let p = Paths::new(base.join("home"), base.join("ws"));
        p.ensure().unwrap();
        save(&p, "rules", "when", "---\nFirst part.\n\n---\nSecond part.", Scope::Project).unwrap();
        let text = view(&p, "rules").unwrap();
        assert!(text.contains("First part.") && text.contains("Second part."), "{text}");
        let _ = std::fs::remove_dir_all(&base);
    }
}
