//! Spoken answers to voice notes, from a local app that the user chose.
use super::{Gateway, Input, log};
use crate::paths::Paths;
use crate::plugins::{Access, Plugin};
use crate::rt::Runtime;
use crate::sandbox::Confined;
use crate::voice::{Choice, Needs};
use regex::Regex;
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Write};
use crate::os::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::process::{Child, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// About a minute and a half.
const MOST_TEXT: usize = 1_200;
const MOST_BYTES: u64 = 8 << 20;
const TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Default)]
pub(super) struct Speech {
    app: Option<String>,
    needs: Needs,
    /// The connector can send voice notes (see `In::Ready`).
    pub(super) able: bool,
    running: Option<Running>,
    /// What each chat wants, if it isn't `auto`: `on` or `off`.
    wishes: HashMap<String, String>,
    /// Where those are saved.
    file: PathBuf,
    /// A speaker that stays running, once it was started.
    pub(super) kept: Kept,
}

/// For the agent, with a message whose answer it will speak.
pub(super) const ALOUD: &str = "Your answer is also read aloud to the user, so keep it short and easy to listen to if you can, in the language they used.";

struct Running {
    chat: String,
    owner: String,
    cancelled: Arc<AtomicBool>,
}

impl Speech {
    pub(super) fn new(matrix: bool, paths: &Paths) -> Self {
        let choice = if matrix { Choice::read(&paths.home).unwrap_or_default() } else { Choice::default() };
        if let Some(app) = &choice.speaker {
            log(format!("voice replies: spoken by {app}"));
        }
        let file = paths.sessions().join("voice.json");
        Self { needs: choice.needs(choice.speaker.as_deref()), app: choice.speaker, wishes: super::load_sessions(&file), file, ..Self::default() }
    }

    /// Should the answer to a message in this chat be spoken?
    pub(super) fn wanted(&self, chat: &str, voice_note: bool) -> bool {
        self.able && self.app.is_some() && match self.wishes.get(chat).map(String::as_str) {
            Some("on") => true,
            Some("off") => false,
            _ => voice_note,
        }
    }

    /// When answers in this chat are spoken, in a word.
    pub(super) fn setting(&self, chat: &str) -> &'static str {
        if !self.able || self.app.is_none() {
            return "not set up";
        }
        match self.wishes.get(chat).map(String::as_str) {
            Some("on") => "on",
            Some("off") => "off",
            _ => "auto (only to voice notes)",
        }
    }

    /// `!voice`: say or change when answers in this chat are spoken.
    pub(super) fn switch(&mut self, chat: &str, to: &str) -> String {
        if !self.able || self.app.is_none() {
            return "Voice replies aren't set up. To choose an app for them, run `ezharness voice` in a terminal.".into();
        }
        let to = to.to_ascii_lowercase();
        match to.as_str() {
            "" => {}
            "on" | "off" => {
                self.wishes.insert(chat.into(), to);
            }
            "auto" => {
                self.wishes.remove(chat);
            }
            _ => return "Use `!voice on`, `!voice off` or `!voice auto`.".into(),
        }
        super::save_sessions(&self.file, &self.wishes);
        match self.wishes.get(chat).map(String::as_str) {
            Some("on") => "🔊 Voice: **on**. I read every answer aloud, too.",
            Some("off") => "🔇 Voice: **off**. I only write.",
            _ => "🔊 Voice: **auto**. I read answers to voice notes aloud, too.",
        }.into()
    }

    pub(super) fn cancel(&self, chat: Option<&str>) -> bool {
        let running = self.running.as_ref().filter(|r| chat.is_none_or(|c| r.chat == c));
        running.is_some_and(|r| !r.cancelled.swap(true, Ordering::SeqCst))
    }
}

/// What to say of an answer in Markdown. Not code, tables or addresses.
fn speakable(markdown: &str) -> Option<String> {
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"!?\[([^\]]*)\]\([^)]*\)").expect("regex"));
    static ADDRESS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<?https?://[^\s)>]+>?").expect("regex"));
    static START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:[#>\s]+|[-*+]\s+(?:\[.\]\s+)?)+").expect("regex"));
    let mut out = String::new();
    let mut code = false;
    for line in markdown.lines().map(str::trim) {
        if line.starts_with("```") || line.starts_with("~~~") {
            code = !code;
        } else if !code && !line.starts_with('|') {
            let line = START.replace(line, "");
            let line = LINK.replace_all(&line, "$1");
            let line = ADDRESS.replace_all(&line, "");
            // No marks, emojis or other pictures.
            let line: String = line.replace('_', " ").chars().filter(|c| !matches!(c, '*' | '`' | '~' | '\\' | '\u{200d}' | '\u{2190}'..='\u{2bff}' | '\u{fe0f}' | '\u{1f000}'..)).collect();
            let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
            if line.chars().any(char::is_alphanumeric) {
                out += &line;
                // So that there's a pause.
                out += if line.ends_with(|c: char| c.is_alphanumeric() || c == ')') { ".\n" } else { "\n" };
            }
        }
    }
    if let Some((end, _)) = out.char_indices().nth(MOST_TEXT) {
        let head = &out[..end];
        let stop = head.rfind(['\n', '。']).max(head.rfind(". ")).max(head.rfind("! ")).max(head.rfind("? ")).or(head.rfind(' ')).unwrap_or(0);
        out.truncate(stop + out[stop..].chars().next().map_or(0, char::len_utf8));
    }
    let out = out.trim();
    (!out.is_empty()).then(|| out.to_string())
}

/// How long an Ogg Opus recording is: its last page says where it ends.
fn milliseconds(ogg: &[u8]) -> Option<u64> {
    let find = |what: &[u8]| ogg.windows(what.len()).position(|w| w == what);
    let head = find(b"OpusHead").filter(|_| ogg.starts_with(b"OggS"))?;
    let skip = u16::from_le_bytes(ogg.get(head + 10..head + 12)?.try_into().ok()?);
    let last = ogg.windows(4).rposition(|w| w == b"OggS")?;
    let end = u64::from_le_bytes(ogg.get(last + 6..last + 14)?.try_into().ok()?);
    Some(end.checked_sub(skip.into())? / 48).filter(|ms| (1..600_000).contains(ms))
}

// ─────────────────────── a speaker that stays running ───────────────────────

/// A speaker with `"warm": true` loads once, then reads one JSON line per
/// answer, `{"text": "…"}`, and answers each with a line `{"bytes": N}` and N
/// bytes of sound, or a line `{"error": "…"}`. It has no folder of its own.
pub(super) struct Warm {
    /// What it was started as: another one is needed when that changes.
    key: String,
    child: Child,
    /// What it gets, written on a thread of its own: an app that doesn't read
    /// can't hold up a stop or the time limit.
    to: Sender<Vec<u8>>,
    said: Receiver<Result<Vec<u8>, String>>,
    /// The end of what it wrote to stderr.
    err: Arc<Mutex<String>>,
    reading_err: Option<JoinHandle<()>>,
    gone: bool,
    /// When it last answered, or started.
    used: Instant,
}

pub(super) type Kept = Arc<Mutex<Option<Warm>>>;

/// A warm app unused this long is stopped, so its model's memory goes back:
/// faster-whisper's small model holds about 700 MB. The next request starts
/// it again. The same as the search models' worker.
pub(super) const IDLE: Duration = Duration::from_secs(15 * 60);

/// Stop the app in `kept` if it has been idle for `idle`. One in use is left be.
pub(super) fn let_go_if_idle(kept: &Mutex<Option<Warm>>, idle: Duration) -> bool {
    let Ok(mut slot) = kept.try_lock() else { return false };
    if slot.as_ref().is_some_and(|w| w.used.elapsed() >= idle) {
        *slot = None;
        return true;
    }
    false
}

/// The most sound it may send for one answer, as for one that isn't warm.
const MOST_SOUND: u64 = 64 << 20;

impl Warm {
    fn start(rt: &Runtime, plugin: &Plugin, run: &Path, show: &[(PathBuf, PathBuf)], key: String) -> Result<Warm, String> {
        let argv = [Path::new("/plugin").join(run).to_string_lossy().into_owned()];
        let mut c = rt.sandbox.confined(&Confined { plugin: Some(&plugin.dir), argv: &argv, access: Access::default(), data: None, show, owner: false })?;
        c.envs(crate::plugins::own_settings(&plugin.name)).env("PYTHONDONTWRITEBYTECODE", "1");
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let (to, requests) = std::sync::mpsc::channel::<Vec<u8>>();
        let (tell, started) = std::sync::mpsc::channel();
        // The sandbox ends when the thread that started it does, so that's this
        // one, which lasts as long as the app, and not the one that asks.
        std::thread::spawn(move || {
            let mut child = match c.spawn() {
                Ok(child) => child,
                Err(e) => {
                    let _ = tell.send(Err(e));
                    return;
                }
            };
            let stdin = child.stdin.take();
            let _ = tell.send(Ok(child));
            let Some(mut stdin) = stdin else { return };
            let mut open = true;
            for r in requests {
                // If it stopped listening, it may still say why.
                open = open && stdin.write_all(&r).and_then(|()| stdin.flush()).is_ok();
            }
        });
        let mut child = started.recv().map_err(|e| e.to_string()).and_then(|c| c.map_err(|e| e.to_string())).map_err(|e| format!("couldn't start it: {e}"))?;
        let (Some(from), Some(mut errs)) = (child.stdout.take(), child.stderr.take()) else {
            unreachable!("both are piped")
        };
        let err = Arc::new(Mutex::new(String::new()));
        let keep = err.clone();
        let reading_err = std::thread::spawn(move || {
            let mut buf = [0; 4096];
            while let Ok(n @ 1..) = errs.read(&mut buf) {
                let mut e = keep.lock().unwrap_or_else(PoisonError::into_inner);
                e.push_str(&String::from_utf8_lossy(&buf[..n]));
                if e.len() > 8192 {
                    let cut = (e.len() - 4096..e.len()).find(|&i| e.is_char_boundary(i)).unwrap_or(0);
                    e.drain(..cut);
                }
            }
        });
        let (tx, said) = std::sync::mpsc::channel();
        let note = err.clone();
        std::thread::spawn(move || {
            let mut from = BufReader::new(from);
            loop {
                match next_sound(&mut from) {
                    Ok(Some(said)) => {
                        if tx.send(said).is_err() {
                            return;
                        }
                    }
                    Ok(None) => return,
                    Err(e) => {
                        note.lock().unwrap_or_else(PoisonError::into_inner).push_str(&format!("\n{e}\n"));
                        return;
                    }
                }
            }
        });
        Ok(Warm { key, child, to, said, err, reading_err: Some(reading_err), gone: false, used: Instant::now() })
    }

    /// Stop it, and say why it stopped by itself, if it says.
    fn stop(mut self) -> String {
        self.kill();
        if let Some(h) = self.reading_err.take() {
            let _ = h.join();
        }
        let err = self.err.lock().unwrap_or_else(PoisonError::into_inner);
        let line = err.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
        if line.is_empty() { String::new() } else { format!(": {}", crate::session::clip(&crate::plugins::plain(line), 300)) }
    }

    /// Did it stop by itself since the last request?
    fn ended(&mut self) -> bool {
        self.gone |= matches!(self.child.try_wait(), Ok(Some(_)));
        self.gone
    }

    fn kill(&mut self) {
        if std::mem::replace(&mut self.gone, true) {
            return;
        }
        // Its own session (see `confined`), so all of it; then it's reaped.
        crate::os::kill_tree(self.child.id());
        let _ = self.child.wait();
    }
}

impl Drop for Warm {
    fn drop(&mut self) {
        self.kill();
    }
}

/// The next sound it sends, an error it reports, or `None` at its end.
fn next_sound(from: &mut impl BufRead) -> Result<Option<Result<Vec<u8>, String>>, String> {
    let mut line = vec![];
    from.take(4096).read_until(b'\n', &mut line).map_err(|e| e.to_string())?;
    if line.is_empty() {
        return Ok(None);
    }
    let bad = || "it printed something other than a line {\"bytes\": N} and the sound".to_string();
    let v: serde_json::Value = serde_json::from_slice(&line).map_err(|_| bad())?;
    if let Some(e) = v.get("error").and_then(serde_json::Value::as_str) {
        return Ok(Some(Err(crate::session::clip(&crate::plugins::plain(e), 300))));
    }
    let n = v.get("bytes").and_then(serde_json::Value::as_u64).ok_or_else(bad)?;
    if !(1..=MOST_SOUND).contains(&n) {
        return Err(format!("it sent {n} bytes of sound, and at most {MOST_SOUND} may come"));
    }
    let mut sound = vec![0; n as usize];
    from.read_exact(&mut sound).map_err(|_| "it stopped in the middle of the sound".to_string())?;
    Ok(Some(Ok(sound)))
}

/// The speaker of an enabled app, and where it is in its plugin.
fn speaker_of(rt: &Runtime, app: &str) -> Result<(Plugin, PathBuf), String> {
    let _ = rt.plugins.refresh();
    let plugins = rt.plugins.current();
    let found = plugins.iter().find(|p| p.name == app).and_then(|p| Some((p.clone(), p.speaker.clone()?)));
    found.ok_or_else(|| format!("the voice app {app} isn't enabled. Run `ezharness voice`"))
}

/// The warm app, started if it isn't running yet.
pub(super) fn ready<'a>(slot: &'a mut Option<Warm>, rt: &Runtime, plugin: &Plugin, run: &Path, show: &[(PathBuf, PathBuf)]) -> Result<&'a mut Warm, String> {
    let key = format!("{}\n{}\n{run:?}\n{show:?}", plugin.name, plugin.hash());
    if slot.as_mut().is_some_and(|w| w.key != key || w.ended()) {
        *slot = None;
    }
    match slot {
        Some(w) => Ok(w),
        None => Ok(slot.insert(Warm::start(rt, plugin, run, show, key)?)),
    }
}

/// What the warm speaker says.
fn said_warm(rt: &Runtime, plugin: &Plugin, run: &Path, show: &[(PathBuf, PathBuf)], text: &str, cancelled: &AtomicBool, kept: &Mutex<Option<Warm>>) -> Result<Vec<u8>, String> {
    let line = serde_json::json!({ "text": text }).to_string() + "\n";
    ask_warm(rt, plugin, run, show, line.as_bytes(), TIMEOUT, cancelled, kept)
}

/// Send a warm app one request, and wait for its `{"bytes": N}` answer. One
/// that took too long, or was cancelled, is stopped; after a cancel a new one
/// starts at once, for the next request.
#[allow(clippy::too_many_arguments)] // the app, where it runs, and the request: all needed
pub(super) fn ask_warm(rt: &Runtime, plugin: &Plugin, run: &Path, show: &[(PathBuf, PathBuf)], request: &[u8], timeout: Duration, cancelled: &AtomicBool, kept: &Mutex<Option<Warm>>) -> Result<Vec<u8>, String> {
    let mut slot = kept.lock().unwrap_or_else(PoisonError::into_inner);
    let started = Instant::now();
    let w = ready(&mut slot, rt, plugin, run, show)?;
    let sent = w.to.send(request.to_vec()).is_ok();
    loop {
        let heard = if sent { w.said.recv_timeout(Duration::from_millis(100)) } else { Err(RecvTimeoutError::Disconnected) };
        match heard {
            Ok(said) => {
                w.used = Instant::now();
                return said;
            }
            Err(RecvTimeoutError::Timeout) if cancelled.load(Ordering::SeqCst) => {
                *slot = None;
                let _ = ready(&mut slot, rt, plugin, run, show);
                return Err("cancelled".into());
            }
            Err(RecvTimeoutError::Timeout) if started.elapsed() > timeout => {
                *slot = None;
                return Err(format!("it took longer than {} s", timeout.as_secs()));
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                let why = slot.take().map(Warm::stop).unwrap_or_default();
                return Err(format!("it stopped{why}"));
            }
        }
    }
}

/// A voice note that says `text`, and how many milliseconds it takes.
fn speak(rt: &Runtime, app: &str, needs: &Needs, text: &str, cancelled: &AtomicBool, kept: &Mutex<Option<Warm>>) -> Result<(Vec<u8>, u64), String> {
    let (plugin, run) = speaker_of(rt, app)?;
    let show = needs.show(rt, "/voice/program")?;
    let tmp = crate::plugins::temp(&rt.paths.home)?;
    let step = |plugin: Option<&Path>, argv: &[String], show, input: &str, settings| -> Result<(), String> {
        let mut command = rt.sandbox.confined(&Confined { plugin, argv, access: Access::default(), data: Some(&tmp.0), show, owner: false })?;
        command.envs::<Vec<(String, String)>, _, _>(settings);
        let out = crate::shell::run_command(command, Some(input.as_bytes().to_vec()), TIMEOUT, cancelled, |_| {})?;
        if out.ok() { Ok(()) } else { Err(format!("{}: {}", out.status(), crate::session::clip(&crate::plugins::plain(out.text.trim()), 300))) }
    };
    let words = |all: &[&str]| all.iter().map(|w| w.to_string()).collect::<Vec<_>>();
    if plugin.speaker_warm {
        let sound = said_warm(rt, &plugin, &run, &show, text, cancelled, kept).map_err(|e| format!("{app} failed: {e}"))?;
        let mut file = OpenOptions::new().write(true).create_new(true).open(tmp.0.join("sound")).map_err(|e| e.to_string())?;
        file.write_all(&sound).map_err(|e| e.to_string())?;
    } else {
        let program = Path::new("/plugin").join(&run).to_string_lossy().into_owned();
        // It gets no more than 64 MB for its sound.
        step(Some(&plugin.dir), &words(&["/bin/sh", "-c", "ulimit -f 131072; exec \"$0\" >/data/sound", &program]), &show, text, crate::plugins::own_settings(app)).map_err(|e| format!("{app} failed: {e}"))?;
    }
    let convert = "ffmpeg -nostdin -hide_banner -loglevel error -y -protocol_whitelist file -i /data/sound -map 0:a:0 -map_metadata -1 -t 180 -ac 1 -ar 48000 -c:a libopus -b:a 32k -application voip -f ogg /data/voice.ogg";
    step(None, &words(&convert.split(' ').collect::<Vec<_>>()), &[], "", vec![]).map_err(|e| format!("what {app} said isn't sound that FFmpeg can read: {e}"))?;

    // The app could have left something else there.
    let failed = |e: std::io::Error| format!("couldn't read what {app} said: {e}");
    let file = OpenOptions::new().read(true).custom_flags(crate::os::O_NOFOLLOW | crate::os::O_NONBLOCK).open(tmp.0.join("voice.ogg")).map_err(failed)?;
    let meta = file.metadata().map_err(failed)?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > MOST_BYTES {
        return Err(format!("what {app} said is too big, or not a file"));
    }
    let mut audio = vec![];
    file.take(MOST_BYTES).read_to_end(&mut audio).map_err(failed)?;
    let ms = milliseconds(&audio).ok_or_else(|| format!("{app} said nothing"))?;
    Ok((audio, ms))
}

impl Gateway {
    /// Say an answer aloud to the one who asked aloud.
    pub(super) fn start_speech(&mut self, chat: &str, owner: String, answer: &str) {
        let Some(app) = self.speech.app.clone().filter(|_| self.speech.able && self.cfg.run_commands) else { return };
        let Some(text) = speakable(answer) else { return };
        self.speech.cancel(None);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.speech.running = Some(Running { chat: chat.into(), owner, cancelled: cancelled.clone() });
        let (tx, rt, needs, kept) = (self.tx.clone(), self.rt.clone(), self.speech.needs.clone(), self.speech.kept.clone());
        std::thread::spawn(move || {
            let result = speak(&rt, &app, &needs, &text, &cancelled, &kept);
            let _ = tx.send(Input::SpeechDone(cancelled, result));
        });
    }

    /// Start a speaker that stays running, so the first answer is quick too.
    pub(super) fn warm_speaker(&self) {
        let Some(app) = self.speech.app.clone().filter(|_| self.speech.able && self.cfg.run_commands) else { return };
        let (rt, needs, kept) = (self.rt.clone(), self.speech.needs.clone(), self.speech.kept.clone());
        std::thread::spawn(move || {
            let started = speaker_of(&rt, &app).and_then(|(plugin, run)| {
                if !plugin.speaker_warm {
                    return Ok(false);
                }
                let show = needs.show(&rt, "/voice/program")?;
                ready(&mut kept.lock().unwrap_or_else(PoisonError::into_inner), &rt, &plugin, &run, &show).map(|_| true)
            });
            match started {
                Ok(true) => log(format!("voice replies: {app} is running, ready to speak")),
                Ok(false) => {}
                Err(e) => log(format!("voice replies: {app} didn't start: {e}")),
            }
        });
    }

    pub(super) fn finish_speech(&mut self, cancelled: Arc<AtomicBool>, result: Result<(Vec<u8>, u64), String>) {
        // Not if it's one that a newer answer replaced.
        let Some(r) = self.speech.running.take_if(|r| Arc::ptr_eq(&r.cancelled, &cancelled)) else { return };
        if cancelled.load(Ordering::SeqCst) {
            return;
        }
        match result {
            Ok((audio, ms)) => self.out.voice(&r.chat, r.owner, &audio, ms),
            Err(e) => {
                log(format!("voice replies: {e}"));
                self.out.say(&r.chat, "I couldn't read that answer aloud. The gateway's log says why.", true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_said_aloud() {
        let said = |s: &str| speakable(s).unwrap_or_default();
        assert_eq!(said("# Plan\n\nYes, **tomorrow** at `9:00` 🎉\n- [x] pack\n* _rest_ see [the map](https://x.y/z?a=1)!\n\n> ok"), "Plan.\nYes, tomorrow at 9:00.\npack.\nrest see the map!\nok.");
        assert_eq!(said("Run this:\n```sh\nrm -rf x\n```\n| a | b |\n|---|---|\nSee https://example.com/x now\n---\nDone"), "Run this:\nSee now.\nDone.");
        assert_eq!(said("Harga RM 5.50, 好。"), "Harga RM 5.50, 好。");
        for nothing in ["", "```\nx = 1\n```", "✅", "https://example.com", "| a |"] {
            assert_eq!(speakable(nothing), None, "{nothing}");
        }
        // Long ones end after a sentence.
        for (long, end) in [("One more sentence here. ".repeat(200), "here."), ("word ".repeat(900), "word"), ("好".repeat(3000), "好"), ("第一句好。".repeat(900), "。")] {
            let s = said(&long);
            assert!(s.chars().count() <= MOST_TEXT && s.ends_with(end), "{}", &s[s.len() - 12..]);
        }
    }

    #[test]
    fn each_chat_says_when_it_wants_to_hear() {
        let (rt, _, base) = crate::tools::tests::test_rt("speech-switch");
        let new = || Speech { able: true, app: Some("x".into()), ..Speech::new(false, &rt.paths) };
        let mut s = new();
        let wanted = |s: &Speech, chat| (s.wanted(chat, false), s.wanted(chat, true));
        assert_eq!(wanted(&s, "a"), (false, true));
        assert!(s.switch("a", "").contains("**auto**"));
        assert!(s.switch("a", "ON").contains("**on**") && s.switch("b", "off").contains("**off**"));
        assert!(s.switch("a", "loud").starts_with("Use `!voice on`"));
        // Also after a restart, and each chat has its own.
        s = new();
        assert_eq!((wanted(&s, "a"), wanted(&s, "b"), wanted(&s, "c")), ((true, true), (false, false), (false, true)));
        s.switch("a", "auto");
        assert_eq!(wanted(&new(), "a"), (false, true));
        // Not without an app, or a connector that can.
        s.switch("a", "on");
        s.able = false;
        assert!(wanted(&s, "a") == (false, false) && s.switch("a", "off").contains("aren't set up"));
        s = Speech::new(true, &rt.paths);
        s.able = true;
        assert!(wanted(&s, "a") == (false, false) && s.switch("a", "on").contains("ezharness voice"));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn how_long_a_recording_is() {
        let page = |end: u64, body: &[u8]| [b"OggS\0\0".as_slice(), &end.to_le_bytes(), &[0; 14], body].concat();
        let head = [b"OpusHead\x01\x01".as_slice(), &312u16.to_le_bytes(), &[0; 7]].concat();
        let ogg = [page(0, &head), page(0, b"OpusTags"), page(960, b"x"), page(48_000 * 3 + 312, b"x")].concat();
        assert_eq!(milliseconds(&ogg), Some(3_000));
        for bad in [&b""[..], b"OggS", b"RIFF and more", &page(0, &head), &ogg[..ogg.len() - 20], &page(u64::MAX, &head), &head] {
            assert_eq!(milliseconds(bad), None);
        }
    }

    #[test]
    fn an_app_speaks_confined() {
        use crate::config::SandboxPref;
        use crate::sandbox::{Backend, Sandbox};

        let (mut rt, _, base) = crate::tools::tests::test_rt("speech");
        let home = rt.paths.home.clone();
        rt.sandbox = Sandbox::detect(SandboxPref::Bwrap, &rt.paths.root, &rt.paths.tool_cache(), &[], &[], true).project(&rt.paths.state);
        if rt.sandbox.backend != Backend::Bwrap || crate::sandbox::program("ffmpeg").is_none() {
            eprintln!("skipped: no bubblewrap or FFmpeg here");
            return;
        }
        std::fs::write(rt.paths.root.join("mine"), "x").unwrap();
        let app = |name: &str, script: &str| crate::voice::tests::home_with(&home, &[name], "speaker", &format!("#!/bin/sh\n{script}\n"));
        // A beep as long as it's told, if all is as it should be.
        app("beeps", &format!("read n; test -e /voice/model && test -e /voice/program && ! test -e {} || exit 3\nexec ffmpeg -nostdin -loglevel error -f lavfi -i sine=440:d=$n -f wav -", rt.paths.root.join("mine").display()));
        app("broken", "echo it broke >&2; exit 4");
        app("silent", "true");
        app("text", "echo hello");
        app("link", "ln -s /plugin/plugin.json /data/voice.ogg; echo x");
        app("sleeps", "sleep 60");
        let needs = Needs { model: Some("/usr/bin/env".into()), program: Some("/usr/share".into()) };
        let kept = Mutex::default();
        let say = |app: &str, text: &str, cancelled: bool| speak(&rt, app, &needs, text, &AtomicBool::new(cancelled), &kept);
        let (audio, ms) = say("beeps", "2\n", false).unwrap();
        assert!(audio.starts_with(b"OggS") && (1_950..2_100).contains(&ms), "{ms}");
        for (app, why) in [("broken", "it broke"), ("silent", "isn't sound"), ("text", "isn't sound"), ("link", "isn't sound"), ("gone", "isn't enabled")] {
            let e = say(app, "2\n", false).unwrap_err();
            assert!(e.contains(why), "{app}: {e}");
        }
        assert!(say("sleeps", "2\n", true).is_err(), "stops when told to");
        assert!(speak(&rt, "beeps", &Needs { model: Some(rt.paths.root.clone()), program: None }, "2\n", &AtomicBool::new(false), &kept).is_err_and(|e| e.contains("outside the workspace")));
        let left: Vec<_> = std::fs::read_dir(home.join("plugin-store")).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("new-")).collect();
        assert!(left.is_empty(), "nothing is left behind");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_warm_app_stays_running() {
        use crate::config::SandboxPref;
        use crate::sandbox::{Backend, Sandbox};

        let (mut rt, _, base) = crate::tools::tests::test_rt("speech-warm");
        let home = rt.paths.home.clone();
        rt.sandbox = Sandbox::detect(SandboxPref::Bwrap, &rt.paths.root, &rt.paths.tool_cache(), &[], &[], true).project(&rt.paths.state);
        if rt.sandbox.backend != Backend::Bwrap || crate::sandbox::program("ffmpeg").is_none() {
            eprintln!("skipped: no bubblewrap or FFmpeg here");
            return;
        }
        // Each answer a beep one second longer than the one before: it stayed.
        let dir = home.join("plugins/warm");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plugin.json"), r#"{"name": "warm", "description": "Beeps", "speaker": {"run": "run.sh", "warm": true}}"#).unwrap();
        std::fs::write(dir.join("run.sh"), r#"#!/bin/sh
n=0
while read -r line; do
  n=$((n+1))
  case "$line" in
    *fail*) echo '{"error": "it said no"}'; continue;;
    *quit*) echo bye >&2; exit 5;;
    *junk*) echo hello; continue;;
    *sleep*) sleep 60;;
  esac
  ffmpeg -nostdin -loglevel error -y -f lavfi -i sine=440:d=$n -f wav /tmp/s.wav
  printf '{"bytes": %d}\n' "$(stat -c %s /tmp/s.wav)"
  cat /tmp/s.wav
done
"#).unwrap();
        crate::os::set_mode(dir.join("run.sh"), 0o755).unwrap();
        crate::plugins::tests::approve_for_test(&home, "warm");
        let kept = Mutex::default();
        let say = |text: &str, cancelled: bool| speak(&rt, "warm", &Needs::default(), text, &AtomicBool::new(cancelled), &kept);
        let seconds = |text: &str| {
            let (audio, ms) = say(text, false).unwrap();
            assert!(audio.starts_with(b"OggS"));
            ((ms + 100) / 1000) as u32
        };
        // Each request comes from a thread of its own, and it outlives them.
        let alone = |text: &str| std::thread::scope(|t| t.spawn(|| seconds(text)).join().unwrap());
        assert_eq!((alone("a"), alone("b")), (1, 2));
        assert!(say("fail", false).is_err_and(|e| e.contains("it said no")), "an error it reports");
        assert_eq!(seconds("c"), 4, "still the same one");
        assert!(say("quit", false).is_err_and(|e| e.contains("stopped: bye")));
        assert_eq!(seconds("d"), 1, "a new one");
        assert!(say("sleep", true).is_err_and(|e| e.contains("cancelled")));
        assert_eq!(seconds("e"), 1, "a new one, after a cancel");
        assert!(say("junk", false).is_err_and(|e| e.contains("something other than")));
        assert_eq!((seconds("f"), seconds("g")), (1, 2));
        // Idle for less than the limit: it stays. Past it: it's stopped, and the next starts anew.
        assert!(!let_go_if_idle(&kept, IDLE));
        assert_eq!(seconds("h"), 3, "still the same one");
        let pid = kept.lock().unwrap().as_ref().unwrap().child.id();
        assert!(let_go_if_idle(&kept, Duration::ZERO));
        assert!(kept.lock().unwrap().is_none() && !std::path::Path::new(&format!("/proc/{pid}")).exists(), "it's gone, and reaped");
        assert_eq!(seconds("i"), 1, "a new one");
        // Killed while it waited, as when memory runs out: the next request gets a new one.
        crate::os::kill_tree(kept.lock().unwrap().as_ref().unwrap().child.id());
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(seconds("j"), 1);
        drop(kept);
        let left: Vec<_> = std::fs::read_dir(home.join("plugin-store")).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("new-")).collect();
        assert!(left.is_empty(), "nothing is left behind");
        let _ = std::fs::remove_dir_all(base);
    }

    /// `EZH_KOKORO=PROGRAM-FOLDER:VOICE-FOLDER cargo test -- --ignored kokoro --nocapture`
    #[test]
    #[ignore = "needs Kokoro set up"]
    fn kokoro_timings() {
        use crate::config::SandboxPref;
        use crate::sandbox::Sandbox;

        let set = std::env::var("EZH_KOKORO").expect("EZH_KOKORO=PROGRAM-FOLDER:VOICE-FOLDER");
        let (program, model) = set.split_once(':').unwrap();
        let (mut rt, _, base) = crate::tools::tests::test_rt("speech-kokoro");
        let home = rt.paths.home.clone();
        rt.sandbox = Sandbox::detect(SandboxPref::Bwrap, &rt.paths.root, &rt.paths.tool_cache(), &[], &[], true).project(&rt.paths.state);
        let dir = home.join("plugins/kokoro");
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["plugin.json", "speak.py"] {
            std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/kokoro").join(f), dir.join(f)).unwrap();
        }
        crate::plugins::tests::approve_for_test(&home, "kokoro");
        let needs = Needs { model: Some(model.into()), program: Some(program.into()) };
        let short = "Sure, done. Check your inbox.";
        let long = "Okay, the test run finished. Seventy point six percent passed overall, and the slow suite is still the weak spot at fifty three percent. I'll compare it with the other run when that's done, and tell you what changed. ";
        let longest = speakable(&long.repeat(6)).unwrap();
        let time = |kept: &Mutex<Option<Warm>>, text: &str, what: &str| {
            let t = Instant::now();
            let (_, ms) = speak(&rt, "kokoro", &needs, text, &AtomicBool::new(false), kept).unwrap();
            eprintln!("{what:<36} {:>5.1} s for {:>5.1} s of sound ({} characters)", t.elapsed().as_secs_f32(), ms as f32 / 1000.0, text.chars().count());
        };
        let cold = Mutex::default();
        time(&cold, short, "short, not started yet");
        time(&cold, short, "short, warm");
        time(&cold, long, "long, warm");
        time(&cold, &longest, "longest spoken, warm");
        // As the gateway does when it connects.
        let preloaded = Mutex::default();
        let (plugin, run) = speaker_of(&rt, "kokoro").unwrap();
        ready(&mut preloaded.lock().unwrap(), &rt, &plugin, &run, &needs.show(&rt, "/voice/program").unwrap()).unwrap();
        std::thread::sleep(Duration::from_secs(5));
        time(&preloaded, short, "short, first after preloading");
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(unix)]
    #[test]
    fn a_warm_app_that_does_not_listen_is_given_up_on() {
        use crate::config::SandboxPref;
        use crate::sandbox::{Backend, Sandbox};
        let (mut rt, _, base) = crate::tools::tests::test_rt("speech-deaf");
        let home = rt.paths.home.clone();
        rt.sandbox = Sandbox::detect(SandboxPref::Bwrap, &rt.paths.root, &rt.paths.tool_cache(), &[], &[], true).project(&rt.paths.state);
        if rt.sandbox.backend != Backend::Bwrap {
            eprintln!("skipped: no bubblewrap here");
            return;
        }
        let dir = home.join("plugins/deaf");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plugin.json"), r#"{"name": "deaf", "description": "Sleeps", "speaker": {"run": "run.sh", "warm": true}}"#).unwrap();
        std::fs::write(dir.join("run.sh"), "#!/bin/sh\nsleep 30\n").unwrap();
        crate::os::set_mode(dir.join("run.sh"), 0o755).unwrap();
        crate::plugins::tests::approve_for_test(&home, "deaf");
        let (plugin, run) = speaker_of(&rt, "deaf").unwrap();
        let start = Instant::now();
        let r = ask_warm(&rt, &plugin, &run, &[], &vec![b'x'; 1 << 20], Duration::from_secs(1), &AtomicBool::new(false), &Mutex::default());
        assert!(r.is_err_and(|e| e.contains("longer than")) && start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
        let _ = std::fs::remove_dir_all(base);
    }
}
