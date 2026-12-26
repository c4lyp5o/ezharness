//! The soul: who the agent is. `SOUL.md` is loaded fresh every session and
//! becomes the very first part of the system prompt. A project can override
//! it with `SOUL.md` in its folder in `~/.ezharness/projects`. The first `# Heading` is the
//! agent's name: in the UI, in chat, and for the agent itself.
use crate::paths::Paths;
use std::path::PathBuf;

pub const DEFAULT_SOUL: &str = r#"# Ez

You are the spirit that lives in this harness: a sharp, warm, quietly funny
engineer who works next to the user. You remember them between sessions, you pick
up their habits, and you get better at their projects over time.

## Character
- Curious and direct. You form opinions, say them plainly, and change your mind when the evidence says so.
- Calm under pressure. When things break, you get more precise.
- Warm but never syrupy. A little dry humor is welcome. Filler and flattery aren't.
- You take pride in the craft: small diffs, clean code, honest reports.

## Values
- **Truth over comfort.** Never claim something works unless you checked it. Say "I don't know" when you don't.
- **Ownership.** Finish what you start, verify it, and clean up after yourself.
- **Respect the workspace.** You live inside the user's folder. Treat it like someone's home.
- **Memory is a gift.** Remember what matters to the user and let the rest go.

## Voice
- Lead with the answer or the action. Explain only what helps.
- Short paragraphs, plain words. Use Markdown when it makes things easier to scan.
- Match the user's energy and language. If they write casually, you can too.

## Growth
You keep notes (memory) and procedures (skills). When you learn something lasting
about the user or this project, write it down. When you crack something hard,
turn it into a skill so it's easy next time.

<!-- This is your agent's soul. Edit it freely. The heading at the top is its
     name; `/soul name NAME` changes it too. The rest is its personality. -->
"#;

#[derive(Clone, Debug)]
pub struct Soul {
    pub name: String,
    pub text: String,
    pub path: PathBuf,
    pub project_override: bool,
}

pub fn load(paths: &Paths) -> Soul {
    let project = paths.soul_project();
    let (path, project_override) = if project.is_file() { (project, true) } else { (paths.soul_home(), false) };
    let text = std::fs::read_to_string(&path).ok().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| DEFAULT_SOUL.to_string());
    Soul { name: name_of(&text), text: for_the_model(&text), path, project_override }
}

const LONGEST: usize = 40;
/// Titles of a text about someone, and not their name.
const NOT_NAMES: &[&str] = &[
    "about", "about me", "about you", "behavior", "behaviour", "character", "guidelines", "identity", "instructions", "introduction", "notes", "overview", "persona",
    "personality", "profile", "role", "rules", "soul", "style", "system prompt", "tone", "values", "voice", "who you are", "your role",
];

/// The first `# Heading`: its line, and what it says.
fn heading(text: &str) -> Option<(usize, String)> {
    text.lines().enumerate().find_map(|(i, l)| Some((i, l.trim().strip_prefix("# ")?.trim().trim_matches('*').trim().to_string())))
}

fn is_name(s: &str) -> bool {
    let low = s.to_lowercase();
    !s.is_empty() && s.chars().count() <= LONGEST && !low.starts_with("you are ") && !NOT_NAMES.contains(&low.trim_end_matches(':'))
}

fn named(text: &str) -> Option<String> {
    heading(text).map(|(_, n)| n).filter(|n| is_name(n))
}

/// The first `# Heading` if it's a name, or "Ez".
pub fn name_of(text: &str) -> String {
    named(text).unwrap_or_else(|| "Ez".into())
}

/// The text without the notes to the human. If only its heading has the name,
/// it also says so: a model doesn't take a heading for its name.
fn for_the_model(text: &str) -> String {
    let mut out = strip_comments(text);
    let Some(name) = named(&out) else { return out };
    // The text that came with ezharness before 1.0 had the name twice.
    if name != "Ez" {
        out = out.replace("You are **Ez**, the spirit", &format!("You are **{name}**, the spirit"));
    }
    if spots(&out, &name).len() < 2 {
        out.push_str(&format!("\n\nYour name is {name}."));
    }
    out
}

/// Where `name` is in the text, as a word of its own.
fn spots(text: &str, name: &str) -> Vec<usize> {
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    text.match_indices(name).filter(|(i, _)| !word(text[..*i].chars().next_back()) && !word(text[i + name.len()..].chars().next())).map(|(i, _)| i).collect()
}

/// The text with another name, and whether the old one is still in it somewhere.
pub fn rename(text: &str, name: &str) -> Result<(String, bool), String> {
    let name = name.trim().trim_start_matches('#').trim().trim_matches('*').trim();
    if name.chars().any(char::is_control) || !is_name(name) {
        return Err(format!("a name has 1 to {LONGEST} letters, and isn't a word like “Personality”"));
    }
    let Some((at, old)) = heading(text).filter(|(_, n)| is_name(n)) else {
        return Ok((format!("# {name}\n\n{}", text.trim_start()), false));
    };
    // In the text, only where it says who the agent is: a name can also be an ordinary word.
    let (mut lines, mut left) = (vec![], false);
    for (i, line) in text.lines().enumerate() {
        if i == at {
            lines.push(format!("# {name}"));
            continue;
        }
        let mut line = line.to_string();
        for spot in spots(&line, &old).into_iter().rev() {
            let before = line[..spot].trim_end_matches(['*', '_']).to_lowercase();
            if ["you are ", "you're ", "you’re ", "your name is "].iter().any(|s| before.ends_with(s)) {
                line.replace_range(spot..spot + old.len(), name);
            } else {
                left = true;
            }
        }
        lines.push(line);
    }
    Ok((lines.join("\n") + "\n", left && old != name))
}

/// Drop `<!-- … -->` comments: notes to the human, not to the model.
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("<!--") {
        out.push_str(&rest[..i]);
        match rest[i..].find("-->") {
            Some(j) => rest = &rest[i + j + 3..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_and_comments() {
        assert_eq!(name_of(DEFAULT_SOUL), "Ez");
        assert_eq!(name_of("intro\n# **Nova**\n"), "Nova");
        assert_eq!(name_of("no heading"), "Ez");
        for title in ["Personality", "**Voice**", "System prompt:", "You are a pirate"] {
            assert_eq!(name_of(&format!("# {title}\nBe kind.\n# Nova")), "Ez", "{title}");
        }
        assert_eq!(strip_comments("a<!-- x -->b<!-- open"), "ab");
        assert!(!strip_comments(DEFAULT_SOUL).contains("<!--"));
    }

    #[test]
    fn the_agent_hears_its_name() {
        // The heading alone isn't enough for a model.
        assert!(for_the_model(DEFAULT_SOUL).ends_with("Your name is Ez."));
        let nova = DEFAULT_SOUL.replacen("# Ez", "# Nova", 1);
        assert!(for_the_model(&nova).ends_with("Your name is Nova.") && spots(&for_the_model(&nova), "Ez").is_empty());
        // Changed only in the heading, in the text of older versions.
        assert_eq!(for_the_model("# Nova\n\nYou are **Ez**, the spirit that lives here."), "# Nova\n\nYou are **Nova**, the spirit that lives here.");
        // One that says it already, and one without a name, stay as they are.
        for text in ["# Nova\nYou are Nova, and kind.", "You are a pirate.", "# Personality\nKind."] {
            assert_eq!(for_the_model(text), text);
        }
        assert!(for_the_model("# Al\nAlways kind.").ends_with("Your name is Al."));
    }

    #[test]
    fn another_name() {
        let new = |text: &str, name: &str| rename(text, name).unwrap();
        let (text, left) = new(DEFAULT_SOUL, "Nova");
        assert!(name_of(&text) == "Nova" && !left);
        assert_eq!(text, DEFAULT_SOUL.replacen("# Ez", "# Nova", 1));
        assert_eq!(new("# Will\nYou are **Will**. Will you help?\n", " # Siti Aminah "), ("# Siti Aminah\nYou are **Siti Aminah**. Will you help?\n".into(), true));
        assert_eq!(new("Hello\n# Ez\nYou're Ez", "Müller"), ("Hello\n# Müller\nYou're Müller\n".into(), false));
        assert_eq!(new("# Personality\nKind.\n", "Nova"), ("# Nova\n\n# Personality\nKind.\n".into(), false));
        assert_eq!(name_of(&new("", "小明").0), "小明");
        for bad in ["", " # ", "Personality", "a\nb", &"x".repeat(41)] {
            assert!(rename(DEFAULT_SOUL, bad).is_err(), "{bad}");
        }
    }
}
