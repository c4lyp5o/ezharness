//! Local transcription of authenticated Matrix voice notes.
use crate::os::Real;
use super::{Gateway, Input, log, proto};
use crate::plugins::Access;
use crate::rt::Runtime;
use crate::sandbox::Confined;
use crate::voice::{Choice, Needs};
use std::fs::{self, OpenOptions};
use std::io::Read;
use crate::os::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const MAX_BYTES: u64 = 8 << 20;
const MAX_TRANSCRIPT: usize = 8_000;
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Default)]
pub(super) struct Voice {
    matrix: bool,
    app: Option<String>,
    needs: Needs,
    pending: Option<Pending>,
    /// A transcriber that stays running, with its model loaded.
    pub(super) kept: super::speech::Kept,
}

struct Pending {
    chat: String,
    owner: String,
    id: String,
    cancelled: Arc<AtomicBool>,
}

impl Voice {
    pub(super) fn new(matrix: bool, home: &Path) -> Self {
        let choice = Choice::read(home).unwrap_or_else(|e| {
            log(format!("voice notes are off: {e}"));
            Choice::default()
        });
        if let Some(app) = choice.app.as_ref().filter(|_| matrix) {
            log(format!("voice notes: transcribed by {app}"));
        }
        Self {
            matrix,
            needs: choice.needs(choice.app.as_deref()),
            app: choice.app,
            pending: None,
            kept: Default::default(),
        }
    }

    pub(super) fn working_in(&self, chat: &str) -> bool {
        self.pending.as_ref().is_some_and(|p| p.chat == chat)
    }

    pub(super) fn enabled(&self) -> bool {
        self.matrix && self.app.is_some()
    }

    pub(super) fn cancel(&self, chat: Option<&str>) -> bool {
        if let Some(p) = &self.pending
            && chat.is_none_or(|chat| p.chat == chat)
        {
            p.cancelled.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }
    pub(super) fn clear_inbox(&self, state: &Path) {
        if !self.matrix {
            return;
        }
        for entry in fs::read_dir(state.join("inbox"))
            .into_iter()
            .flatten()
            .flatten()
        {
            if entry.file_name().to_string_lossy().starts_with("voice-") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Open only the connector's temporary voice file and unlink it before reading.
/// The workspace never receives the audio and the decoder only gets its bytes.
fn take_audio(state: &Path, file: &proto::File) -> Result<Vec<u8>, String> {
    let failed = |_| "I couldn't read the temporary voice note.".to_string();
    let inbox = state.join("inbox").real().map_err(failed)?;
    let path = Path::new(&file.path);
    let parent = path.parent().and_then(|p| p.real().ok());
    let name = path
        .file_name()
        .filter(|name| name.to_string_lossy().starts_with("voice-"));
    let Some(name) = name.filter(|_| parent.as_ref() == Some(&inbox)) else {
        return Err("I couldn't locate the temporary voice note.".into());
    };
    let path = inbox.join(name);
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(crate::os::O_NOFOLLOW | crate::os::O_NONBLOCK)
        .open(&path)
        .map_err(failed)?;
    let metadata = file.metadata().map_err(failed)?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err("I couldn't read the temporary voice note.".into());
    }
    fs::remove_file(path).map_err(failed)?;
    if metadata.len() == 0 || metadata.len() > MAX_BYTES {
        return Err("The voice note was empty or over 8 MiB.".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_BYTES {
        return Err("The voice note was empty or over 8 MiB.".into());
    }
    Ok(bytes)
}

fn transcribe(
    rt: &Runtime,
    app: &str,
    needs: Needs,
    audio: Vec<u8>,
    cancelled: &AtomicBool,
    kept: &Mutex<Option<super::speech::Warm>>,
) -> Result<String, String> {
    let _ = rt.plugins.refresh();
    let plugins = rt.plugins.current();
    let Some(plugin) = plugins
        .iter()
        .find(|p| p.name == app && p.transcriber.is_some())
    else {
        return Err(
            "The voice app isn't available. Check it with `ezharness voice` in a terminal.".into(),
        );
    };
    let run = plugin.transcriber.as_ref().expect("transcriber");
    let show = needs.show(rt, "/voice/recognizer").map_err(|e| {
        log(format!("voice notes: {e}"));
        "The voice app's files aren't where they should be. Run `ezharness voice` in a terminal."
    })?;
    if plugin.transcriber_warm {
        let mut request = format!("{{\"bytes\": {}}}\n", audio.len()).into_bytes();
        request.extend_from_slice(&audio);
        let said = super::speech::ask_warm(rt, plugin, run, &show, &request, TRANSCRIBE_TIMEOUT, cancelled, kept).map_err(|e| {
            log(format!("voice notes: {app} failed: {e}"));
            if e.starts_with("it took longer") {
                "The voice note took too long to transcribe. Try a shorter one.".to_string()
            } else {
                "I couldn't transcribe that voice note. Check the voice app or send it as text.".to_string()
            }
        })?;
        let text = String::from_utf8_lossy(&said);
        let text = text.trim();
        if text.is_empty() {
            return Err("I couldn't detect speech in that voice note.".into());
        }
        if text.len() > MAX_TRANSCRIPT {
            return Err("The voice transcript was too long. Try a shorter note.".into());
        }
        return Ok(text.to_owned());
    }
    let argv = [Path::new("/plugin")
        .join(run)
        .to_string_lossy()
        .into_owned()];
    let mut command = rt
        .sandbox
        .confined(&Confined {
            plugin: Some(&plugin.dir),
            argv: &argv,
            access: Access::default(),
            data: None,
            show: &show,
            owner: false,
        })
        .map_err(|_| "Local voice transcription needs bubblewrap.".to_string())?;
    command.envs(crate::plugins::own_settings(&plugin.name));
    let failed = || {
        "I couldn't transcribe that voice note. Check the voice app or send it as text."
            .to_string()
    };
    let out = crate::shell::run_command_with(
        command,
        Some(audio),
        Some(Stdio::null()),
        TRANSCRIBE_TIMEOUT,
        cancelled,
        |_| {},
    )
    .map_err(|_| failed())?;
    if out.timed_out {
        return Err("The voice note took too long to transcribe. Try a shorter one.".into());
    }
    if !out.ok() {
        return Err(failed());
    }
    let text = out.text.trim();
    if text.is_empty() {
        return Err("I couldn't detect speech in that voice note.".into());
    }
    if out.dropped != 0 || text.len() > MAX_TRANSCRIPT {
        return Err("The voice transcript was too long. Try a shorter note.".into());
    }
    Ok(text.to_owned())
}

impl Gateway {
    pub(super) fn start_voice(
        &mut self,
        chat: String,
        owner: String,
        id: String,
        files: Vec<proto::File>,
        private: bool,
    ) {
        if !self.voice.matrix || !private {
            self.out.say(
                &chat,
                "Voice notes need an encrypted direct Matrix chat.",
                true,
            );
            return;
        }
        let audio = match files.as_slice() {
            [file] => take_audio(&self.out.conn.state, file),
            _ => Err(
                "I couldn't download that voice note. Try one under 2 minutes and 8 MiB.".into(),
            ),
        };
        let Some(app) = self.voice.app.clone().filter(|_| self.cfg.run_commands) else {
            self.out.say(
                &chat,
                "Voice notes are off. To choose an app for them, run `ezharness voice` in a terminal.",
                true,
            );
            return;
        };
        let audio = match audio {
            Ok(audio) => audio,
            Err(error) => {
                self.out.say(&chat, &error, true);
                return;
            }
        };
        if self.voice.pending.is_some() {
            self.out.say(
                &chat,
                "I'm already transcribing a voice note. Please resend this one in a moment.",
                true,
            );
            return;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        self.voice.pending = Some(Pending {
            chat,
            owner,
            id,
            cancelled: cancelled.clone(),
        });
        let tx = self.tx.clone();
        let rt = self.rt.clone();
        let needs = self.voice.needs.clone();
        let kept = self.voice.kept.clone();
        std::thread::spawn(move || {
            let result = transcribe(&rt, &app, needs, audio, &cancelled, &kept);
            let _ = tx.send(Input::VoiceDone(result));
        });
    }

    pub(super) fn finish_voice(&mut self, result: Result<String, String>) {
        let Some(pending) = self.voice.pending.take() else {
            return;
        };
        if pending.cancelled.load(Ordering::SeqCst) {
            return;
        }
        match result {
            Ok(mut transcript) => {
                self.ensure_chat(&pending.chat);
                // What was said is what's remembered.
                if let Some(origin) = self.origins.get_mut(&pending.id) {
                    origin.2 = transcript.clone();
                }
                if self.speech.wanted(&pending.chat, true) {
                    if let Some(c) = self.chats.get_mut(&pending.chat) {
                        c.spoken_by = Some(pending.owner);
                    }
                    transcript += &format!("\n\n<system-reminder>The user said this in a voice note. {}</system-reminder>", super::speech::ALOUD);
                }
                // Speech never answers an approval or invokes a chat shortcut.
                self.dispatch_prompt(pending.chat, pending.id, transcript);
            }
            Err(error) => {
                self.out.say(&pending.chat, &error, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn voice_audio_is_unlinked_and_cannot_follow_links() {
        let (_, _, base) = crate::tools::tests::test_rt("voice-inbox");
        let inbox = base.join("inbox");
        fs::create_dir_all(&inbox).unwrap();
        let outside = base.join("outside");
        fs::write(&outside, b"unrelated private file").unwrap();
        let take = |path: &Path| {
            take_audio(
                &base,
                &proto::File {
                    path: path.to_string_lossy().into_owned(),
                    name: "fixture".into(),
                    mime: "audio/ogg".into(),
                },
            )
        };
        let note = inbox.join("voice-note");
        fs::write(&note, b"audio fixture").unwrap();
        assert_eq!(take(&note).unwrap(), b"audio fixture");
        assert!(!note.exists());
        assert!(take(&outside).is_err());
        std::os::unix::fs::symlink(&outside, &note).unwrap();
        assert!(take(&note).is_err());
        fs::remove_file(&note).unwrap();
        fs::hard_link(&outside, &note).unwrap();
        assert!(take(&note).is_err());
        assert_eq!(fs::read(&outside).unwrap(), b"unrelated private file");
        Voice::default().clear_inbox(&base);
        assert!(note.exists());
        Voice {
            matrix: true,
            ..Voice::default()
        }
        .clear_inbox(&base);
        assert!(!note.exists());
        fs::File::create(&note)
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        assert!(take(&note).is_err());
        assert!(!note.exists());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn each_app_gets_its_own_files() {
        use crate::config::SandboxPref;
        use crate::sandbox::{Backend, Sandbox};

        let (mut rt, _, base) = crate::tools::tests::test_rt("voice-apps");
        let (home, root) = (rt.paths.home.clone(), rt.paths.root.clone());
        rt.sandbox = Sandbox::detect(
            SandboxPref::Bwrap,
            &root,
            &rt.paths.tool_cache(),
            &[],
            &[],
            true,
        );
        if rt.sandbox.backend != Backend::Bwrap {
            eprintln!("skipped: no bubblewrap here");
            return;
        }
        let script = "#!/bin/sh\ncat\ncat /voice/model/words /voice/model 2>/dev/null\ntouch /voice/model/new 2>/dev/null && echo WROTE\nls /voice\n";
        crate::voice::tests::home_with(&home, &["one", "two"], "transcriber", script);
        let (file, folder) = (base.join("file"), base.join("folder"));
        fs::write(&file, "from a file\n").unwrap();
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("words"), "from a folder\n").unwrap();
        let hear = |app: &str, model: &Path| {
            let needs = Needs {
                model: Some(model.into()),
                program: None,
            };
            transcribe(&rt, app, needs, b"audio\n".to_vec(), &AtomicBool::new(false), &Mutex::default())
        };
        assert_eq!(hear("one", &file).unwrap(), "audio\nfrom a file\nmodel");
        assert_eq!(
            hear("two", &folder).unwrap(),
            "audio\nfrom a folder\nmodel"
        );
        assert!(hear("gone", &file).unwrap_err().contains("isn't available"));
        for no in [&root, &base, &base.join("missing")] {
            let e = hear("one", no).unwrap_err();
            assert!(e.contains("aren't where they should be"), "{e}");
        }
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn a_warm_transcriber_keeps_its_model_loaded() {
        use crate::config::SandboxPref;
        use crate::sandbox::{Backend, Sandbox};

        let (mut rt, _, base) = crate::tools::tests::test_rt("voice-warm");
        let (home, root) = (rt.paths.home.clone(), rt.paths.root.clone());
        rt.sandbox = Sandbox::detect(SandboxPref::Bwrap, &root, &rt.paths.tool_cache(), &[], &[], true).project(&rt.paths.state);
        if rt.sandbox.backend != Backend::Bwrap {
            eprintln!("skipped: no bubblewrap here");
            return;
        }
        // It counts the notes it heard: the count goes on while it stays running.
        let dir = home.join("plugins/warm");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("plugin.json"), r#"{"name": "warm", "description": "Listens", "transcriber": {"run": "run.sh", "warm": true}}"#).unwrap();
        fs::write(dir.join("run.sh"), r#"#!/bin/sh
n=0
while read -r line; do
  bytes=$(echo "$line" | tr -dc 0-9)
  said=$(head -c "$bytes")
  n=$((n+1))
  case "$said" in
    *quiet*) echo '{"bytes": 1}'; printf ' '; continue;;
    *quit*) echo gone >&2; exit 3;;
  esac
  out="note $n: $said"
  printf '{"bytes": %d}
%s' "${#out}" "$out"
done
"#).unwrap();
        crate::os::set_mode(dir.join("run.sh"), 0o755).unwrap();
        crate::plugins::tests::approve_for_test(&home, "warm");
        let model = base.join("model");
        fs::write(&model, "weights").unwrap();
        let kept = Mutex::default();
        let hear = |said: &str| {
            let needs = Needs { model: Some(model.clone()), program: None };
            transcribe(&rt, "warm", needs, said.as_bytes().to_vec(), &AtomicBool::new(false), &kept)
        };
        assert_eq!((hear("hello").unwrap(), hear("again").unwrap()), ("note 1: hello".into(), "note 2: again".into()));
        assert!(hear("quiet").unwrap_err().contains("couldn't detect speech"));
        assert!(hear("quit").unwrap_err().contains("couldn't transcribe"));
        assert_eq!(hear("back").unwrap(), "note 1: back", "a new one after it stopped");
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn voice_is_off_until_an_app_is_chosen() {
        let (_, _, base) = crate::tools::tests::test_rt("voice-off");
        assert!(!Voice::new(true, &base).enabled());
        fs::write(base.join("voice.json"), r#"{"app": "one"}"#).unwrap();
        assert!(Voice::new(true, &base).enabled());
        assert!(!Voice::new(false, &base).enabled(), "only over Matrix");
        fs::write(base.join("voice.json"), "{").unwrap();
        assert!(!Voice::new(true, &base).enabled());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn speech_stays_prompt_text_while_an_approval_waits() {
        use super::super::{TurnView, Waiting, tests::gateway};
        use crate::rt::lock;
        use std::sync::mpsc;

        let (rt, _, base) = crate::tools::tests::test_rt("voice-approval");
        let (mut gateway, _) = gateway(rt, &base.join("connector"));
        let chat = "fixture";
        gateway.ensure_chat(chat);
        gateway.active = Some(chat.into());
        let (reply, answer) = mpsc::channel();
        let active = gateway.chats.get_mut(chat).unwrap();
        let session = active.conv.meta.id.clone();
        active.view = Some(TurnView::new(false));
        active.waiting = Some(Waiting::Approval {
            admin: false,
            reply,
            always: false,
            turn: false,
            req: 0,
            msg: None,
        });
        for transcript in ["y", "!new"] {
            gateway.voice.pending = Some(Pending {
                chat: chat.into(),
                owner: "@alice:test".into(),
                id: "note".into(),
                cancelled: Arc::default(),
            });
            gateway.finish_voice(Ok(transcript.into()));
        }
        let active = gateway.chats.get(chat).unwrap();
        assert_eq!(active.conv.meta.id, session);
        assert!(matches!(answer.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert_eq!(lock(&active.conv.ctl.inbox).iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["y", "!new"]);
        let _ = fs::remove_dir_all(base);
    }
}
