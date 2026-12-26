//! Voice notes are off until the user picks an app to transcribe them, with
//! `ezharness voice` in a terminal, and so are spoken replies to them. An app is
//! an enabled plugin that has a `transcriber` or a `speaker`. The choice is in
//! `~/.ezharness/voice.json`.
use crate::os::Real;
use crate::paths::{tilde, write_atomic};
use crate::plugins::{self, Listed, Status};
use crate::rt::Runtime;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    /// The app in use. None: voice notes are off.
    pub app: Option<String>,
    /// The app that says the answers. None: they're only written.
    #[serde(default)]
    pub speaker: Option<String>,
    /// What each app needs, also while another one is in use.
    #[serde(default)]
    apps: BTreeMap<String, Needs>,
}

/// Files or folders an app gets to read.
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
pub struct Needs {
    /// Shown to it as `/voice/model`.
    pub model: Option<PathBuf>,
    /// Shown to it as `/voice/recognizer`, or `/voice/program` if it speaks.
    pub program: Option<PathBuf>,
}

impl Choice {
    pub fn read(home: &Path) -> Result<Choice, String> {
        let p = home.join("voice.json");
        match std::fs::read_to_string(&p) {
            Ok(s) => serde_json::from_str(&s).map_err(|e| format!("{} is damaged ({e}). Delete it, then run `ezharness voice`", tilde(&p))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Choice::default()),
            Err(e) => Err(format!("{}: {e}", tilde(&p))),
        }
    }

    fn write(&self, home: &Path) -> Result<(), String> {
        let p = home.join("voice.json");
        let s = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        write_atomic(&p, s.as_bytes()).map_err(|e| format!("{}: {e}", tilde(&p)))
    }

    pub fn needs(&self, app: Option<&str>) -> Needs {
        app.and_then(|a| self.apps.get(a)).cloned().unwrap_or_default()
    }
}

impl Needs {
    /// What to show the app, and where.
    pub fn show(&self, rt: &Runtime, program: &str) -> Result<Vec<(PathBuf, PathBuf)>, String> {
        let all = [(&self.model, "/voice/model"), (&self.program, program)];
        all.into_iter().filter_map(|(path, to)| Some((path.as_ref()?, to))).map(|(path, to)| Ok((locate(path, &rt.paths.home, Some(&rt.paths.root))?, to.into()))).collect()
    }
}

/// Where something an app needs really is. The app can read all of it, so it
/// can't be in the workspace, or a folder that holds the workspace or a home.
pub fn locate(path: &Path, home: &Path, root: Option<&Path>) -> Result<PathBuf, String> {
    let real = path.real().ok().filter(|p| path.is_absolute() && (p.is_file() || p.is_dir())).ok_or_else(|| format!("{} isn't a file or folder", tilde(path)))?;
    let holds = |p: &Path| p.real().is_ok_and(|p| p.starts_with(&real));
    if root.is_some_and(|r| path.starts_with(r) || real.starts_with(r) || holds(r)) {
        return Err(format!("{} must be outside the workspace", tilde(path)));
    }
    if holds(home) || holds(&crate::config::home_dir()) {
        return Err(format!("{} holds your home folder. Pick a folder with just what the app needs", tilde(path)));
    }
    Ok(real)
}

/// `ezharness voice`. Returns the exit code.
pub fn cli(home: &Path) -> i32 {
    let (stdin, stdout) = (std::io::stdin(), std::io::stdout());
    // The app hears the user, so a person has to choose it: nothing piped.
    let r = if stdin.is_terminal() && stdout.is_terminal() { pick(home, &mut stdin.lock(), &mut stdout.lock()) } else { Err("run `ezharness voice` in a terminal, to choose".into()) };
    match r {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("ezharness: {e}");
            2
        }
    }
}

struct Terminal<'a> {
    input: &'a mut dyn BufRead,
    out: &'a mut dyn Write,
}

impl Terminal<'_> {
    fn ask(&mut self, question: &str) -> Result<String, String> {
        let _ = write!(self.out, "{question}").and_then(|_| self.out.flush());
        let mut line = String::new();
        match self.input.read_line(&mut line) {
            Ok(n) if n > 0 => Ok(line.trim().to_string()),
            _ => Err("no answer, so nothing changed".into()),
        }
    }
}

fn pick(home: &Path, input: &mut dyn BufRead, out: &mut dyn Write) -> Result<(), String> {
    let t = &mut Terminal { input, out };
    let old = Choice::read(home)?;
    let mut new = old.clone();
    let all = plugins::listed(home)?;
    let apps = |has: fn(&&Listed) -> bool| all.iter().filter(has).collect::<Vec<_>>();
    new.app = choose(t, home, "Voice notes", "faster-whisper", &apps(|p| p.transcriber), &old.app, &mut new.apps)?;
    if new.app.is_some() {
        new.speaker = choose(t, home, "Voice replies", "piper", &apps(|p| p.speaker), &old.speaker, &mut new.apps)?;
    }
    if new == old {
        let _ = writeln!(t.out, "Nothing changed.");
        return Ok(());
    }
    new.write(home)?;
    let done = match (&new.app, &new.speaker) {
        (None, _) => "Voice notes are off.".into(),
        (Some(a), None) => format!("{a} will transcribe your voice notes, on this computer. The answers are only written."),
        (Some(a), Some(s)) => format!("{a} will transcribe your voice notes and {s} will read the answers aloud, on this computer."),
    };
    let _ = writeln!(t.out, "\n{done} Restart the gateway to apply it.");
    Ok(())
}

/// Let the user choose one of `all` apps. Also asks what it needs.
fn choose(t: &mut Terminal, home: &Path, what: &str, example: &str, all: &[&Listed], now: &Option<String>, needs: &mut BTreeMap<String, Needs>) -> Result<Option<String>, String> {
    let (apps, off): (Vec<&Listed>, Vec<&Listed>) = all.iter().partition(|p| p.status == Status::On);
    let state = match now {
        None => "off".into(),
        Some(a) if apps.iter().any(|p| p.name == *a) => a.clone(),
        Some(a) => format!("{a}, which isn't enabled, so they don't work"),
    };
    let mut menu = format!("{what}: {state}\n\n");
    if !apps.is_empty() || now.is_some() {
        menu += "  0  off\n";
    }
    for (i, p) in apps.iter().enumerate() {
        menu += &format!("  {}  {} — {}\n", i + 1, p.label, p.description);
    }
    for p in &off {
        menu += &format!("  -  {}: to use it, first run `ezharness plugins enable {}`\n", p.label, p.name);
    }
    if apps.is_empty() && off.is_empty() {
        menu += &format!("You have no apps for this. Add one with `ezharness plugins add {example}`, or your own: see docs/voice.md.\n");
    }
    let _ = writeln!(t.out, "{menu}");
    if apps.is_empty() && now.is_none() {
        return Ok(None);
    }

    let answer = t.ask("Pick a number (Enter changes nothing): ")?;
    let app = match answer.as_str() {
        "" => return Ok(now.clone()),
        "0" => return Ok(None),
        n => n.parse::<usize>().ok().and_then(|n| apps.get(n.checked_sub(1)?)).ok_or("that isn't on the list, so nothing changed")?.name.clone(),
    };
    let needs = needs.entry(app.clone()).or_default();
    for (what, path) in [("Model file or folder", &mut needs.model), ("Program or its folder, if it isn't installed in /usr", &mut needs.program)] {
        let mut problem = String::new();
        loop {
            let old = path.as_deref().map_or("none".into(), tilde);
            let new = match t.ask(&format!("{problem}{what} [{old}] (Enter keeps it, - for none): "))?.as_str() {
                "" => path.clone(),
                "-" => None,
                p => Some(std::path::absolute(crate::config::expand_tilde(p)).map_err(|e| e.to_string())?),
            };
            match new.as_deref().map(|p| locate(p, home, None)) {
                Some(Err(e)) => problem = format!("{e}.\n"),
                _ => {
                    *path = new;
                    break;
                }
            }
        }
    }
    let _ = writeln!(t.out);
    Ok(Some(app))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A home with these voice apps in it, enabled.
    pub fn home_with(home: &Path, apps: &[&str], kind: &str, script: &str) {
        for app in apps {
            let dir = home.join("plugins").join(app);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("plugin.json"), format!(r#"{{"name": "{app}", "description": "Listens", "{kind}": "run.sh"}}"#)).unwrap();
            std::fs::write(dir.join("run.sh"), script).unwrap();
            crate::os::set_mode(dir.join("run.sh"), 0o755).unwrap();
            plugins::tests::approve_for_test(home, app);
        }
    }

    #[test]
    fn choosing_an_app() {
        let base = std::env::temp_dir().join(format!("ezh-voice-pick-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        std::fs::create_dir_all(base.join("folder")).unwrap();
        std::fs::write(base.join("file"), "model").unwrap();
        let run = |answers: &str| {
            let mut out = vec![];
            let r = pick(&home, &mut answers.as_bytes(), &mut out);
            (r, String::from_utf8(out).unwrap())
        };
        let (file, folder) = (base.join("file"), base.join("folder"));
        let (r, out) = run("");
        assert!(r.is_ok() && out.contains("Voice notes: off") && out.contains("You have no apps for this. Add one with `ezharness plugins add faster-whisper`") && out.ends_with("Nothing changed.\n"), "{out}");

        home_with(&home, &["one", "two"], "transcriber", "#!/bin/sh\n");
        let (_, out) = run("\n");
        assert!(out.contains("  0  off") && out.contains("  1  one — Listens") && out.contains("  2  two"), "{out}");
        assert!(Choice::read(&home).unwrap().app.is_none(), "off until chosen");
        let missing = base.join("missing");
        for bad in ["3\n".into(), "-1\n".into(), "two\n".into(), format!("1\n{}\n", missing.display())] {
            assert!(run(&bad).0.is_err(), "{bad}");
            assert!(!home.join("voice.json").exists(), "{bad}");
        }

        // A path that's wrong is asked for again.
        let (r, out) = run(&format!("1\n{}\n{}\n-\n", missing.display(), file.display()));
        let gone = tilde(&missing);
        assert!(r.is_ok() && out.contains(&format!("{gone} isn't a file or folder")) && !out.contains(&format!("[{gone}]")), "{out}");
        run(&format!("2\n{}\n\n", folder.display())).0.unwrap();
        let c = Choice::read(&home).unwrap();
        assert_eq!((c.app.as_deref(), c.needs(Some("two"))), (Some("two"), Needs { model: Some(folder.clone()), program: None }));
        // Back to the first: it still has its own paths.
        run("1\n\n\n").0.unwrap();
        let c = Choice::read(&home).unwrap();
        assert_eq!((c.app.as_deref(), c.needs(Some("one")).model), (Some("one"), Some(file)));

        // An app for replies, which are off until chosen. Then one without the other.
        home_with(&home, &["talks"], "speaker", "#!/bin/sh\n");
        let (_, out) = run("\n\n");
        assert!(out.contains("Voice notes: one") && out.contains("Voice replies: off\n\n  0  off\n  1  talks — Listens") && out.ends_with("Nothing changed.\n"), "{out}");
        assert!(run("2\n").0.is_err() && run("\n2\n").0.is_err(), "each list has its own");
        let (r, out) = run(&format!("\n1\n{}\n-\n", folder.display()));
        assert!(r.is_ok() && out.contains("one will transcribe your voice notes and talks will read the answers aloud"), "{out}");
        let c = Choice::read(&home).unwrap();
        assert_eq!((c.app.as_deref(), c.speaker.as_deref(), c.needs(Some("talks")).model), (Some("one"), Some("talks"), Some(folder)));
        assert!(run("\n0\n").1.contains("The answers are only written."));

        plugins::turn_off(&home, "one").unwrap();
        let (r, out) = run("0\n");
        assert!(r.is_ok() && out.contains("Voice notes: one, which isn't enabled") && out.contains("ezharness plugins enable one"), "{out}");
        let c = Choice::read(&home).unwrap();
        assert_eq!((c.app, c.speaker), (None, None));
        std::fs::write(home.join("voice.json"), "{").unwrap();
        assert!(Choice::read(&home).is_err_and(|e| e.contains("damaged")));
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(unix)]
    #[test]
    fn an_app_only_reads_what_it_should() {
        let base = std::env::temp_dir().real().unwrap().join(format!("ezh-voice-read-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (home, root, model) = (base.join("a/home"), base.join("b/ws"), base.join("model"));
        for d in [&home, &root.join("in"), &model] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::os::unix::fs::symlink(root.join("in"), base.join("link")).unwrap();
        let see = |p: &Path| locate(p, &home, Some(&root));
        assert_eq!(see(&model), Ok(model.clone()));
        for no in [&root, &root.join("in"), &base.join("b"), &base.join("link"), &home, &base.join("a"), &base, Path::new("/"), &crate::config::home_dir(), Path::new("model"), &base.join("gone"), Path::new("/dev/null")] {
            assert!(see(no).is_err(), "{}", no.display());
        }
        let _ = std::fs::remove_dir_all(base);
    }
}
