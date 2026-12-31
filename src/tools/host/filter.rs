//! Treat log fields as private by default. Only diagnostic text survives.
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

static ERROR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)error|fail|panic|warn|denied|timeout|timed out|refused|critical|fatal|exception|killed|unhealthy"
).unwrap()
});
static LABEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"pass|pwd|secret|bearer|cookie|token|auth|credential|key|sessionid|signature|private|connectionstring|databaseurl|webhook|clientid|accesscode|recoverycode|onetimecode|mnemonic|seedphrase"
).unwrap()
});
static DATA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)://|%[a-f0-9]{2}|[a-z0-9+/=_-]{24,}|[a-z0-9+/_-]{6,}={1,2}(?:\s|$)|\b(?:gh[pousr]_|github_pat_|glpat-|sk[-_]|rk_(?:live|test)_|xox[baprs]-|AKIA|ASIA|AIza|ya29\.|eyJ|basic\s+|otp\b|pin\b|dsn\b)|\S+:\S+@|[a-f0-9]{16,}"
).unwrap()
});

fn label(text: &str) -> bool {
    let compact: String = text
        .bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|b| b.to_ascii_lowercase() as char)
        .collect();
    LABEL.is_match(&compact)
}

fn opaque(word: &str) -> bool {
    if word.len() < 8 {
        return false;
    }
    if word.bytes().any(|b| b.is_ascii_uppercase())
        && word.bytes().any(|b| b.is_ascii_lowercase())
        && word.bytes().any(|b| b.is_ascii_digit())
    {
        return true;
    }
    if word.len() < 12 {
        return false;
    }
    let mut counts = [0u16; 128];
    for byte in word.bytes() {
        counts[byte as usize] += 1;
    }
    let entropy: f64 = counts
        .iter()
        .filter(|&&n| n != 0)
        .map(|&n| {
            let p = f64::from(n) / word.len() as f64;
            -p * p.log2()
        })
        .sum();
    entropy >= 3.5
}

fn safe(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
        && !text.contains(['\\', '{', '}'])
        && !label(text)
        && !DATA.is_match(text)
        && !text
            .split(|c: char| !c.is_ascii_alphanumeric() && !"+/_-".contains(c))
            .any(opaque)
}

// Never serialize the source object, including its arbitrary field names.
fn diagnostic(value: &Value, depth: usize) -> Option<&str> {
    if depth > 8 {
        return None;
    }
    match value {
        Value::Object(map) => map.iter().find_map(|(key, v)| {
            let key = key.to_ascii_lowercase();
            if !key.is_ascii() || label(&key) {
                return None;
            }
            match key.as_str() {
                "message" | "msg" | "error" | "reason" if v.is_string() => v.as_str(),
                "context" | "event" | "errors" | "error" | "details" | "log" => {
                    diagnostic(v, depth + 1)
                }
                _ => None,
            }
        }),
        Value::Array(items) => items.iter().find_map(|v| diagnostic(v, depth + 1)),
        _ => None,
    }
}

fn excerpt(line: &str) -> Option<String> {
    if line.len() > 1024 || line.chars().any(char::is_control) {
        return None;
    }
    let trimmed = line.trim_start();
    if trimmed.starts_with('{')
        || trimmed
            .strip_prefix('[')
            .is_some_and(|s| s.trim_start().starts_with(['{', '[', '"']))
    {
        let record: Value = serde_json::from_str(line).ok()?;
        let text = diagnostic(&record, 0)?;
        let level = record
            .get("level")
            .or_else(|| record.get("severity"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if safe(text)
            && matches!(
                level.as_str(),
                "error" | "warn" | "warning" | "fatal" | "critical" | "panic"
            )
        {
            return Some(format!("{level} {text}"));
        }
        return (safe(text) && ERROR.is_match(text)).then(|| text.to_owned());
    }
    (safe(line) && ERROR.is_match(line)).then(|| line.to_owned())
}

#[derive(Default)]
pub(super) struct Found {
    pub excerpts: Vec<String>,
    /// How many lines there were.
    pub read: usize,
    /// How many of them look like a problem, but aren't shown.
    pub withheld: usize,
}

pub(super) fn excerpts(lines: impl Iterator<Item = String>) -> Found {
    // Both sources arrive newest first. Inspect boundaries before returning
    // anything, including when the oldest record begins inside a PEM block.
    let lines: Vec<_> = lines.take(500).collect();
    let mut block = false;
    let mut output = vec![];
    for (i, line) in lines.iter().enumerate() {
        if line.contains("-----END ") {
            block = true;
        }
        if line.contains("-----BEGIN ") {
            if !block {
                output.clear();
            }
            block = false;
            continue;
        }
        if block {
            continue;
        }
        if lines.get(i + 1).is_some_and(|previous| {
            let prev = previous.trim_end();
            prev.ends_with([':', '=']) && label(prev)
        }) {
            continue;
        }
        if let Some(text) = excerpt(line) {
            output.push(text);
        }
    }
    let problems = lines.iter().filter(|l| ERROR.is_match(l)).count();
    Found {
        read: lines.len(),
        withheld: problems.saturating_sub(output.len()),
        excerpts: output,
    }
}
