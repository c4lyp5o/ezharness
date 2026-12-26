//! `~/.ezharness/config.toml`: the same settings as the environment
//! variables, with friendlier names. Each key becomes its variable, so the
//! rest of the harness never knows which file a setting came from.
use super::SandboxPref;
use toml::{Table, Value};

#[derive(Clone, Copy)]
enum Kind {
    Text,
    Number,
    Switch,
    /// A switch whose variable means the opposite (`run_commands` → `NO_RUN_COMMANDS`).
    Inverted,
    /// A list, joined with this separator.
    List(char),
    /// Text that must be one this function accepts; the rest says what it accepts.
    Checked(fn(&str) -> bool, &'static str),
}
use Kind::*;

type Key = (&'static str, &'static str, Kind);

const SECTIONS: &[(&str, &[Key])] = &[
    ("model", &[
        ("name", "EZHARNESS_MODEL", Text),
        ("base_url", "EZHARNESS_BASE_URL", Text),
        ("provider", "EZHARNESS_PROVIDER", Checked(|v| super::AiProvider::parse(v).is_some(), "openai or anthropic")),
        ("context", "EZHARNESS_AI_CONTEXT", Checked(|v| crate::llm::parse_context(v).is_some(), "a size like 128k or 1m")),
        ("compact_at", "EZHARNESS_AI_COMPACT_AT", Checked(|v| crate::llm::parse_compact_at(v).is_some(), "a share like 90%")),
        ("reasoning_effort", "EZHARNESS_REASONING_EFFORT", Text),
        ("max_output_tokens", "EZHARNESS_MAX_OUTPUT_TOKENS", Number),
        ("turn_budget_tokens", "EZHARNESS_TURN_BUDGET_TOKENS", Number),
        ("job_budget_tokens", "EZHARNESS_JOB_BUDGET_TOKENS", Number),
        ("max_steps", "EZHARNESS_MAX_STEPS", Number),
        ("timeout_secs", "EZHARNESS_TIMEOUT_SECS", Number),
        ("prompt_cache", "EZHARNESS_PROMPT_CACHE", Switch),
        ("stream_usage", "EZHARNESS_STREAM_USAGE", Switch),
    ]),
    ("agent", &[
        ("checker_model", "EZHARNESS_CHECKER_MODEL", Text),
        ("run_commands", "EZHARNESS_NO_RUN_COMMANDS", Inverted),
        ("read_secrets", "EZHARNESS_READ_SECRETS", Switch),
        ("web", "EZHARNESS_WEB", Switch),
        ("look_back_after", "EZHARNESS_LOOK_BACK_AFTER", Checked(|v| v.parse::<usize>().is_ok(), "a whole number of tool calls; 0 turns it off")),
    ]),
    ("memory", &[
        ("learn", "EZHARNESS_MEMORY_LEARN", Checked(|v| matches!(v, "chat" | "local"), "chat or local")),
    ]),
    ("sandbox", &[
        ("backend", "EZHARNESS_SANDBOX_BACKEND", Checked(|v| SandboxPref::parse(v).is_some(), "auto, bwrap, landlock or off")),
        ("folders", "EZHARNESS_SANDBOX", List(if cfg!(windows) { ';' } else { ':' })),
        ("net", "EZHARNESS_SANDBOX_NET", Switch),
        ("sites", "EZHARNESS_SANDBOX_SITES", List(',')),
        ("outside", "EZHARNESS_SANDBOX_OUTSIDE", Switch),
    ]),
    ("terminal", &[
        ("show_thinking", "EZHARNESS_SHOW_THINKING", Switch),
        ("mouse", "EZHARNESS_MOUSE", Switch),
        ("color", "EZHARNESS_COLOR", Text),
    ]),
    ("gateway", &[
        ("allow", "EZHARNESS_GATEWAY_ALLOW", List(',')),
        ("steps", "EZHARNESS_GATEWAY_STEPS", Checked(|v| matches!(v, "card" | "thread"), "card or thread")),
        ("connector", "EZHARNESS_GATEWAY_CONNECTOR", Text),
    ]),
    ("matrix", &[
        ("allow_unencrypted", "EZHARNESS_MATRIX_ALLOW_UNENCRYPTED", Switch),
        ("require_verified", "EZHARNESS_MATRIX_REQUIRE_VERIFIED", Switch),
        ("trust_reactions", "EZHARNESS_MATRIX_TRUST_REACTIONS", Switch),
        ("log", "EZHARNESS_MATRIX_LOG", Text),
    ]),
];

/// The variables a `config.toml` sets. Anything unknown is an error, so a
/// misspelled `[sandbox]` key can't quietly do nothing.
pub fn parse(text: &str) -> Result<Vec<(String, String)>, String> {
    let table: Table = text.parse().map_err(|e: toml::de::Error| format!("{}{}", line_of(text, &e), e.message()))?;
    let mut vars = Vec::new();
    for (section, value) in &table {
        let Some((_, keys)) = SECTIONS.iter().find(|(s, _)| s == section) else {
            return Err(format!("unknown section [{section}]. Sections: {}", join(SECTIONS.iter().map(|(s, _)| *s))));
        };
        let Value::Table(t) = value else { return Err(format!("`{section}` must be a section: [{section}]")) };
        for (key, value) in t {
            if key == "api_key" || key == "password" {
                return Err(format!("`{section}.{key}`: keys and passwords don't go in this file. Put them in ~/.ezharness/.env"));
            }
            let Some((_, var, kind)) = keys.iter().find(|(k, ..)| k == key) else {
                return Err(format!("unknown setting `{key}` in [{section}]. Settings there: {}", join(keys.iter().map(|(k, ..)| *k))));
            };
            let v = to_text(value, *kind).map_err(|want| format!("`{section}.{key}` must be {want}"))?;
            if !v.trim().is_empty() {
                vars.push((var.to_string(), v));
            }
        }
    }
    Ok(vars)
}

fn to_text(v: &Value, kind: Kind) -> Result<String, String> {
    let on_off = |b: bool| if b { "1" } else { "0" }.to_string();
    let clean = |s: &str| !s.contains('\0');
    match (kind, v) {
        (Text, Value::String(s)) if clean(s) => Ok(s.clone()),
        (Text, _) => Err("text in quotes".into()),
        (Number, Value::Integer(n)) if *n > 0 => Ok(n.to_string()),
        (Number, _) => Err("a whole number above 0".into()),
        (Switch, Value::Boolean(b)) => Ok(on_off(*b)),
        (Inverted, Value::Boolean(b)) => Ok(on_off(!*b)),
        (Switch | Inverted, _) => Err("true or false".into()),
        (List(sep), Value::Array(a)) => {
            let items: Option<Vec<&str>> = a.iter().map(Value::as_str).collect();
            match items {
                Some(items) if items.iter().all(|s| clean(s) && !s.contains(sep)) => Ok(items.join(&sep.to_string())),
                _ => Err(format!("a list of texts without `{sep}`")),
            }
        }
        (List(_), _) => Err("a list: [\"…\", \"…\"]".into()),
        (Checked(ok, _), Value::String(s)) if ok(s) => Ok(s.clone()),
        // `context = 200000` without quotes is fine too.
        (Checked(ok, _), Value::Integer(n)) if ok(&n.to_string()) => Ok(n.to_string()),
        (Checked(_, want), _) => Err(want.into()),
    }
}

fn line_of(text: &str, e: &toml::de::Error) -> String {
    e.span().and_then(|s| text.get(..s.start)).map(|before| format!("line {}: ", before.matches('\n').count() + 1)).unwrap_or_default()
}

fn join<'a>(names: impl Iterator<Item = &'a str>) -> String {
    names.collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_become_variables() {
        let v = parse(
            "[model]\nname = \"m\"\nprovider = \"anthropic\"\ncontext = 200000\nmax_steps = 50\nprompt_cache = false\n\
             [agent]\nrun_commands = false\n\
             [sandbox]\nbackend = \"bwrap\"\nfolders = [\"~/a\", \"/b\"]\nnet = true\nsites = [\"a.org\", \"*.b.org\"]\noutside = true\n\
             [gateway]\nallow = [\"@a:x\", \"@b:y\"]\nconnector = \"\"\n",
        )
        .unwrap();
        let get = |k: &str| v.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str());
        assert_eq!(get("EZHARNESS_MODEL"), Some("m"));
        assert_eq!(get("EZHARNESS_PROVIDER"), Some("anthropic"));
        assert_eq!(get("EZHARNESS_AI_CONTEXT"), Some("200000"));
        assert_eq!(get("EZHARNESS_MAX_STEPS"), Some("50"));
        assert_eq!(get("EZHARNESS_PROMPT_CACHE"), Some("0"));
        assert_eq!(get("EZHARNESS_NO_RUN_COMMANDS"), Some("1"));
        assert_eq!((get("EZHARNESS_SANDBOX"), get("EZHARNESS_SANDBOX_BACKEND")), (Some(if cfg!(windows) { "~/a;/b" } else { "~/a:/b" }), Some("bwrap")));
        assert_eq!((get("EZHARNESS_SANDBOX_SITES"), get("EZHARNESS_SANDBOX_OUTSIDE")), (Some("a.org,*.b.org"), Some("1")));
        assert_eq!(get("EZHARNESS_GATEWAY_ALLOW"), Some("@a:x,@b:y"));
        assert_eq!(get("EZHARNESS_GATEWAY_CONNECTOR"), None, "empty counts as unset");
        assert!(parse("").unwrap().is_empty());
    }

    #[test]
    fn mistakes_are_errors() {
        for (text, want) in [
            ("[sandbox]\nbakend = \"bwrap\"", "unknown setting `bakend` in [sandbox]"),
            ("[sanbox]\nbackend = \"bwrap\"", "unknown section [sanbox]"),
            ("[sandbox]\nbackend = \"bwarp\"", "auto, bwrap, landlock or off"),
            ("[sandbox]\nnet = \"no\"", "`sandbox.net` must be true or false"),
            ("[agent]\nmode = \"auto\"", "unknown setting `mode` in [agent]"),
            ("[gateway]\nallow = \"@a:x\"", "a list"),
            ("[model]\nmax_steps = 0", "above 0"),
            ("[model]\napi_key = \"sk-secret\"", ".env"),
            ("sandbox = \"off\"", "must be a section"),
            ("[model]\nname = \"m\"\noops", "line 3"),
        ] {
            let e = parse(text).unwrap_err();
            assert!(e.contains(want), "{text}: {e}");
            assert!(!e.contains("sk-secret"), "{e}");
        }
    }

    /// The example file is all comments; with them removed it must be valid.
    #[test]
    fn example_file_is_valid() {
        let text: String = include_str!("../../config.example.toml").lines().filter(|l| !l.starts_with("# ")).map(|l| l.strip_prefix('#').unwrap_or(l)).collect::<Vec<_>>().join("\n");
        let n = parse(&text).unwrap().len();
        let all: usize = SECTIONS.iter().map(|(_, k)| k.len()).sum();
        assert!(n > 10 && n <= all, "{n} of {all}");
    }
}
