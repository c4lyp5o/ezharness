//! `ezharness send` and `ezharness tell`: how another program under the owner's
//! account hands the running gateway a file for the owner, or a task for the agent.
//!
//! Each call is a folder in `told/`, in the workspace's own folder. The agent's
//! sandbox hides that, so its commands can't write there. The gateway's side is
//! `gateway/told.rs`.

use crate::os::DirBuilderExt;
use crate::paths::{self, Paths};
use serde::{Deserialize, Serialize};
use std::fs::{File, TryLockError};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// In the folder of one call: what it wants, and the file to send.
pub const REQUEST: &str = "request.json";
pub const FILE: &str = "file";
/// Whether it's in the owner's chat now, and how the agent answered.
pub const TAKEN: &str = "taken.json";
pub const ANSWER: &str = "answer.json";
/// The gateway holds this lock while it runs.
pub const LOCK: &str = "gateway";

const MAX_TEXT: usize = 16_000;
/// The gateway looks several times a second, unless it's busy with something.
const PICKED_UP_IN: Duration = Duration::from_secs(30);
/// As long as the agent's own files get.
const POSTED_IN: Duration = Duration::from_secs(300);

pub const HELP: &str = "\
usage: ezharness [-C DIR] send FILE [\"NOTE\"]
       ezharness [-C DIR] tell [--wait] \"MESSAGE\"

For scripts and other AI agents on this computer, while the gateway runs.

  send   post a file (up to 50 MB) in the owner's private chat. The agent isn't
         asked, but it learns that the file was sent.
  tell   give the agent a task. The owner sees the message and the answer in
         their private chat. With --wait, the answer is printed here too.

Put MESSAGE and NOTE in quotes, or use - to read them from standard input.
The agent knows that a program wrote it, not the owner: it can't approve
anything. What needs the owner's OK waits for them, or is left for them.

  -C DIR   the gateway's workspace, if more than one gateway runs

Exit codes: 0 done, 1 it didn't work, 2 wrong usage.";

#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    Help,
    Send { file: PathBuf, note: String },
    Tell { text: String, wait: bool },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Request {
    Send { name: String, note: String },
    Tell { text: String, wait: bool },
}

#[derive(Serialize, Deserialize)]
pub struct Reply {
    pub ok: bool,
    pub text: String,
}

impl Reply {
    pub fn write(self, to: &Path) {
        // If the caller is gone, so is its folder.
        if to.parent().is_some_and(Path::is_dir)
            && let Ok(body) = serde_json::to_vec(&self)
        {
            let _ = paths::write_atomic(to, &body);
        }
    }
    fn read(from: &Path) -> Option<Result<String, String>> {
        let r: Reply = serde_json::from_slice(&std::fs::read(from).ok()?).ok()?;
        Some(if r.ok { Ok(r.text) } else { Err(r.text) })
    }
}

/// `args` is what comes after `send` or `tell`.
pub fn parse(command: &str, args: &[String]) -> Result<Call, String> {
    let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
    if matches!(args[..], ["-h" | "--help"]) {
        return Ok(Call::Help);
    }
    let mut wait = false;
    if command == "tell" {
        if args.first() == Some(&"--wait") {
            args.remove(0);
            wait = true;
        } else if args.len() > 1 && args[0] != "--" && args.last() == Some(&"--wait") {
            args.pop();
            wait = true;
        }
    }
    if args.first() == Some(&"--") {
        args.remove(0);
    } else if let Some(flag) = args.first().filter(|a| a.starts_with("--") && !a.contains(char::is_whitespace)) {
        return Err(format!("{command} has no option `{flag}` (see: ezharness {command} --help)"));
    }
    match (command, &args[..]) {
        ("send", [file]) => Ok(Call::Send { file: file.into(), note: String::new() }),
        ("send", [file, note]) => Ok(Call::Send { file: file.into(), note: note.to_string() }),
        ("tell", [text]) => Ok(Call::Tell { text: text.to_string(), wait }),
        (_, []) => Err(format!("{command} what? See: ezharness {command} --help")),
        // A prompt can start with these words too: better not to guess whom it's for.
        _ => Err(format!("put the text after `{command}` in quotes, or use - to read it from standard input. To run it as a prompt instead: ezharness -- {command} …")),
    }
}

pub fn cli(home: &Path, root: Option<&Path>, call: &Call) -> i32 {
    match run(home, root, call) {
        Ok(said) => {
            println!("{said}");
            0
        }
        Err(e) => {
            eprintln!("ezharness: {e}");
            1
        }
    }
}

pub(crate) fn run(home: &Path, root: Option<&Path>, call: &Call) -> Result<String, String> {
    let (request, file) = match call {
        Call::Help => return Ok(HELP.into()),
        Call::Send { file, note } => {
            let meta = std::fs::metadata(file).map_err(|e| format!("{}: {e}", file.display()))?;
            if meta.is_dir() {
                return Err(format!("{} is a folder. Send a zip of it", file.display()));
            }
            if !meta.is_file() {
                return Err(format!("{} isn't a regular file", file.display()));
            }
            if meta.len() > crate::tools::MAX_SENT as u64 {
                return Err(format!("{} is too big to send: at most {} MB", file.display(), crate::tools::MAX_SENT >> 20));
            }
            let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
            (Request::Send { name, note: text(note)? }, Some(file))
        }
        Call::Tell { text: said, wait } => {
            let said = text(said)?;
            if said.is_empty() {
                return Err("there's no message to give the agent".into());
            }
            (Request::Tell { text: said, wait: *wait }, None)
        }
    };
    let told = gateway(home, root)?;
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    // The gateway takes them by name, so in order.
    let folder = Folder(told.join(format!("{at:020}-{}", std::process::id())));
    std::fs::DirBuilder::new().mode(0o700).create(&folder.0).map_err(|e| format!("{}: {e}", folder.0.display()))?;
    if let Some(file) = file {
        std::fs::copy(file, folder.0.join(FILE)).map_err(|e| format!("{}: {e}", file.display()))?;
    }
    let body = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
    paths::write_atomic(&folder.0.join(REQUEST), &body).map_err(|e| format!("{}: {e}", folder.0.display()))?;

    let started = Instant::now();
    let taken = loop {
        if let Some(reply) = Reply::read(&folder.0.join(TAKEN)) {
            break reply?;
        }
        folder.still_served(&told)?;
        // Taking it back can fail: then the gateway was just in time.
        if started.elapsed() > PICKED_UP_IN && std::fs::remove_file(folder.0.join(REQUEST)).is_ok() {
            return Err("the gateway runs, but didn't take it. Is it from before version 1.2? Then restart it".into());
        }
        if started.elapsed() > POSTED_IN {
            return Err("posting it in the chat takes too long. It may still arrive, so look there before you try again".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if !matches!(request, Request::Tell { wait: true, .. }) {
        return Ok(taken);
    }
    loop {
        if let Some(reply) = Reply::read(&folder.0.join(ANSWER)) {
            return reply;
        }
        folder.still_served(&told)?;
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A message or note, which `-` reads from standard input.
fn text(arg: &str) -> Result<String, String> {
    let mut said = arg.to_string();
    if arg == "-" {
        said.clear();
        std::io::stdin().take(MAX_TEXT as u64 * 4 + 1).read_to_string(&mut said).map_err(|e| format!("standard input: {e}"))?;
    }
    let said = said.trim();
    if said.chars().count() > MAX_TEXT {
        return Err(format!("the text is too long: at most {MAX_TEXT} characters. Put the rest in a file in the agent's workspace"));
    }
    Ok(said.into())
}

struct Folder(PathBuf);

impl Folder {
    fn still_served(&self, told: &Path) -> Result<(), String> {
        // A gateway that starts clears what was there.
        if self.0.is_dir() && served(told) {
            return Ok(());
        }
        // It may have answered right before it stopped.
        for reply in [ANSWER, TAKEN] {
            if let Some(Err(e)) = Reply::read(&self.0.join(reply)) {
                return Err(e);
            }
        }
        Err("the gateway stopped or restarted before this was done. Look in the chat before you try again".into())
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Does a gateway look at this folder?
fn served(told: &Path) -> bool {
    File::open(told.join(format!("{LOCK}.lock"))).is_ok_and(|f| matches!(f.try_lock(), Err(TryLockError::WouldBlock)))
}

/// Where the gateway looks: the one of this workspace, or the only one that runs.
fn gateway(home: &Path, root: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(root) = root {
        let told = Paths::new(home.into(), root.into()).told();
        return if served(&told) { Ok(told) } else { Err(format!("no gateway runs in {}. Start it first: ezharness -C DIR gateway", root.display())) };
    }
    let mut running: Vec<_> = paths::projects(home).into_iter().map(|(state, root)| (state.join(paths::TOLD), root)).filter(|(told, _)| served(told)).collect();
    match running.len() {
        1 => Ok(running.remove(0).0),
        0 => Err(format!("no gateway runs with the home folder {}. Start it first, or restart it if it's from before version 1.2", home.display())),
        _ => Err(format!("more than one gateway runs. Say which with -C: {}", running.iter().map(|(_, root)| root.display().to_string()).collect::<Vec<_>>().join(", "))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &[&str]) -> Vec<String> {
        line.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn what_is_meant_is_never_guessed() {
        let tell = |line: &[&str]| parse("tell", &words(line));
        let task = |text: &str, wait| Ok(Call::Tell { text: text.into(), wait });
        assert_eq!(tell(&["Test the build"]), task("Test the build", false));
        assert_eq!(tell(&["--wait", "Test it"]), task("Test it", true));
        assert_eq!(tell(&["Test it", "--wait"]), task("Test it", true));
        assert_eq!(tell(&["--", "--wait"]), task("--wait", false));
        assert_eq!(tell(&["--help"]), Ok(Call::Help));
        for bad in [&["me", "a", "joke"][..], &[], &["--wait"], &["--now", "Test it"]] {
            assert!(tell(bad).is_err(), "{bad:?}");
        }
        assert!(tell(&["me", "a", "joke"]).unwrap_err().contains("ezharness -- tell"));
        assert_eq!(parse("send", &words(&["a.apk", "New"])), Ok(Call::Send { file: "a.apk".into(), note: "New".into() }));
        assert!(parse("send", &words(&["me", "the", "news"])).is_err());
    }

    #[test]
    fn without_a_gateway_it_says_so_and_leaves_nothing() {
        let (rt, _, base) = crate::tools::tests::test_rt("tell-nobody");
        let (home, root) = (&rt.paths.home, &rt.paths.root);
        let call = Call::Tell { text: "Test it".into(), wait: true };
        assert!(run(home, None, &call).unwrap_err().contains("no gateway runs"));
        assert!(run(home, Some(root), &call).unwrap_err().contains("no gateway runs in"));
        assert!(run(home, None, &Call::Send { file: root.clone(), note: String::new() }).unwrap_err().contains("folder"));
        assert!(run(home, None, &Call::Tell { text: "x".repeat(MAX_TEXT + 1), wait: false }).unwrap_err().contains("too long"));
        assert!(!rt.paths.told().exists());
        let _ = std::fs::remove_dir_all(base);
    }
}
