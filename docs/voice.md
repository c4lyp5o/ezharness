# Send voice notes and hear replies

Send a voice note in your encrypted Matrix direct chat. The app you choose turns it into text on your machine. The bot replies in the same chat.

First turn on voice notes: follow this page from the top to step 4. Then, if you like, let the bot
[speak its answers](#hear-the-answers).

Voice notes are **off** until you choose an app. Three come with ezharness. **If you don't know which,
take faster-whisper.**

| App | Good for | Languages |
|---|---|---|
| **Whisper** (whisper.cpp) | one small program, no Python | one model for many, detected or fixed |
| **faster-whisper** | the same models, usually faster. Needs Python and about 400 MB | one model for many, detected or fixed |
| **Vosk** | a small install. Needs Python. Lowercase text without punctuation, and more mistakes | one per model, so pick yours |

You can also [use another app](#use-another-app).

## 1. Set up an app

Install FFmpeg, then set up the app you want. Keep its files outside the gateway workspace.
The gateway needs bubblewrap and its Matrix connector state outside the workspace.
Use a gateway and connector from the same release.

### Whisper

Build the `whisper-cli` program from whisper.cpp. A build with `-DBUILD_SHARED_LIBS=OFF`
keeps its Whisper libraries in the executable so the sandbox can run it using system
libraries. Download a local model such as `ggml-tiny.bin` for automatic language detection.
[Whisper build instructions](https://github.com/ggml-org/whisper.cpp#quick-start) · [Model downloads](https://github.com/ggml-org/whisper.cpp/blob/master/models/README.md)

### faster-whisper

```sh
mkdir -p ~/.local/share/ezharness-voice && cd ~/.local/share/ezharness-voice
uv venv --python /usr/bin/python3 faster-whisper
uv pip install --link-mode copy --python faster-whisper/bin/python faster-whisper
faster-whisper/bin/python -c 'from faster_whisper import download_model; download_model("base", output_dir="faster-whisper-model")'
```

The last line downloads the model. On a computer with 4 cores, a two-minute note took about:

| model | time | |
|---|---|---|
| `tiny` | 8 seconds | more mistakes |
| **`base`** | 12 seconds | a good choice for most |
| `small` | 32 seconds | the fewest mistakes |

### Vosk

```sh
mkdir -p ~/.local/share/ezharness-voice && cd ~/.local/share/ezharness-voice
uv venv --python /usr/bin/python3 vosk
uv pip install --link-mode copy --python vosk/bin/python vosk
```

Then download a [model for your language](https://alphacephei.com/vosk/models) and unpack it there.

Both use your system's Python, because the sandbox can't see one in your home folder. Without
uv, use `/usr/bin/python3 -m venv FOLDER` and `FOLDER/bin/pip install …`.

## 2. Approve its plugin

Run one of these:

```sh
ezharness plugins add whisper
ezharness plugins add faster-whisper
ezharness plugins add vosk
```

Review the approval screen and confirm. Use the same ezharness home as the gateway.

## 3. Choose it

```sh
ezharness voice
```

Pick the app from the list, then say where its files are:

| App | Model | Program |
|---|---|---|
| **Whisper** | the `.bin` file | `whisper-cli`, unless it's already in `/usr/local/bin` or `/usr/bin` |
| **faster-whisper** | the folder `faster-whisper-model` | the folder `faster-whisper` |
| **Vosk** | the unpacked model folder | the folder `vosk` |

Then restart the gateway:

```sh
systemctl --user restart ezharness-gateway
```

For a fixed language, put `EZHARNESS_PLUGIN_WHISPER__LANGUAGE=en` or
`EZHARNESS_PLUGIN_FASTER_WHISPER__LANGUAGE=en` in the gateway's `~/.ezharness/.env` before
you restart it.

## 4. Send a short note

Send a recording with your Matrix app's voice recorder. The bot answers in text,
and [aloud](#hear-the-answers) if you turned that on. Notes can be up to two minutes and 8 MiB. [Runbook](messaging-runbook.md#voice-notes)

## Later

- **Switch apps, or turn voice notes off:** run `ezharness voice` again, then restart the
  gateway. Each app keeps its own files, so you can switch back without entering them again.
- The choice is in `~/.ezharness/voice.json`.

## Hear the answers

The bot can read its answers aloud, in a voice note of its own. The text always comes too. This is
**off** until you choose an app for it. **Piper** comes with ezharness.

Turn on voice notes first. Then:

1. Set Piper up, with a voice from [Piper's list](https://huggingface.co/rhasspy/piper-voices) (you can
   [listen to them](https://rhasspy.github.io/piper-samples/) first):

   ```sh
   mkdir -p ~/.local/share/ezharness-voice && cd ~/.local/share/ezharness-voice
   uv venv --python /usr/bin/python3 piper
   uv pip install --link-mode copy --python piper/bin/python piper-tts
   piper/bin/python -m piper_tts.download_voices en_US-lessac-medium --download-dir piper-voice
   ```

2. Approve it and choose it. `ezharness voice` asks about voice notes first, where Enter changes
   nothing, then about replies. Piper's model is the folder `piper-voice`, and its program the
   folder `piper`:

   ```sh
   ezharness plugins add piper
   ezharness voice
   systemctl --user restart ezharness-gateway
   ```

### Or Kokoro, kept loaded

[Kokoro](https://huggingface.co/hexgrad/Kokoro-82M) sounds more natural than Piper. Its plugin
loads once and stays running, so it's ready for each answer. After 15 minutes unused it stops,
to give back its memory, and the next answer starts it again:

```sh
cd ~/.local/share/ezharness-voice
uv venv --python /usr/bin/python3 kokoro
uv pip install --link-mode copy --python kokoro/bin/python kokoro-onnx
mkdir kokoro-voice && cd kokoro-voice
for f in kokoro-v1.0.onnx voices-v1.0.bin; do
  curl -LO https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0/$f
done
```

Then `ezharness plugins add kokoro` and `ezharness voice`: its model is the folder `kokoro-voice`, its
program the folder `kokoro`. Choose its voice and speed in `~/.ezharness/.env`, with
[`EZHARNESS_PLUGIN_KOKORO__VOICE` and the others](environment.md).

- It holds about 890 MB of memory while the gateway runs, or 450 MB with
  `EZHARNESS_PLUGIN_KOKORO__SMALL_MEMORY=1`, which makes it about a third slower.
- On four CPU cores, a short answer takes about 1.5 s, and the longest one spoken (a minute of
  sound) about 35 s. The gateway starts it when it connects, so the first answer is as quick.
- The environment takes 160 MB, the voice folder 354 MB.

### When it speaks

Say so in chat. Each chat remembers its own setting:

| send | the bot reads aloud |
|---|---|
| `!voice on` | every answer |
| `!voice off` | nothing |
| `!voice auto` | only answers to voice notes (the default) |
| `!voice` | (tells you the current setting) |

### Good to know

- It skips code, tables and web addresses, and stops after about a minute and a half. An answer that
  is only those isn't spoken.
- A voice speaks one language. Piper has none for Malay. The Indonesian one is `id_ID-news_tts-medium`.
- Keep one voice in the folder. For another, use another folder.
- Before it sends one, the bot checks again that only you and it are in the chat.

## Use another app

Any program on your machine that turns speech into text, or text into speech, can be a voice app.
**Your agent can make it for you:** run `ezharness plugins add plugin-maker`, restart ezharness, and
ask it, for example "make me a voice app that reads answers aloud with espeak-ng". It writes and
tests the plugin, and tells you what to run. Only you can turn it on.

To make it yourself, put your program behind a small plugin, like `my-voice/plugin.json`:

```json
{
  "name": "my-voice",
  "version": "1.0",
  "description": "My own voice apps",
  "transcriber": "listen.sh",
  "speaker": "speak.sh"
}
```

| field | reads on stdin | writes to stdout |
|---|---|---|
| `transcriber`, for voice notes | the recording, usually Ogg Opus | only the words |
| `speaker`, for replies | plain text | only the sound: WAV, MP3 or anything else FFmpeg reads |

One of the two is enough. Each must be executable. Short examples:
[Whisper](../plugins/whisper/transcribe.sh), [Vosk](../plugins/vosk/transcribe.py) and
[Piper](../plugins/piper/speak.py). Approve it with `ezharness plugins add ./my-voice`, then choose
it with `ezharness voice`.

- `/voice/model` is the model file or folder you gave. The program or its folder is
  `/voice/recognizer` for a transcriber, and `/voice/program` for a speaker. A folder can hold a
  Python environment, for example. All are read-only.
- Links inside a folder only work if they lead to somewhere in that folder or in `/usr`.
- It has no network, can't see your workspace, and has to finish within 90 seconds.
- To keep it loaded between answers, write `"speaker": {"run": "speak.py", "warm": true}`. The
  gateway starts it when it connects. It reads one JSON line per answer, `{"text": "…"}`, and
  answers each with a line `{"bytes": N}` followed by N bytes of sound, or a line
  `{"error": "…"}`. It has no `/data` folder. When it's cancelled, takes too long or stops, a new
  one is started. [Kokoro](../plugins/kokoro/speak.py) is an example.
- A transcriber can stay loaded too: `"transcriber": {"run": "listen.py", "warm": true}`. It
  starts with the first voice note. For each one it reads a line `{"bytes": N}` followed by
  N bytes of the recording, and answers with a line `{"bytes": N}` followed by N bytes of
  the words, or a line `{"error": "…"}`. [faster-whisper](../plugins/faster-whisper/transcribe.py)
  is an example. It keeps its model in memory for as long as the gateway runs.
- A folder can't hold your home folder or the workspace, or be inside the workspace.

## If something fails

- **The bot treats the recording like a file.** Voice notes are off: run `ezharness voice`,
  choose an app, and restart the gateway. Check that both binaries are current. Audio files
  sent as ordinary attachments still follow the file path.
- **`The voice app isn't available.`** Run `ezharness voice` with the gateway's ezharness
  home. If the app has to be enabled again, it says how.
- **`The voice app's files aren't where they should be.`** They were moved or deleted, or are
  inside the workspace. Run `ezharness voice` and give their new place. The gateway's log
  says which one.
- **The answer is only text, or `I couldn't read that answer aloud.`** Run `ezharness voice` to
  see that an app is chosen for replies, and restart the gateway. Look for `voice replies` in its log:
  `journalctl --user -u ezharness-gateway`.
- **`Local voice transcription needs bubblewrap.`** Use `/sandbox` in the gateway
  workspace to check the available backend.
- **`The voice note took too long to transcribe.`** Use a smaller model or a faster app.
- **`I couldn't transcribe that voice note.`** Check that FFmpeg is installed, that you
  gave the files in [step 3](#3-choose-it) and not swapped, and that the clip plays.
  Send a shorter recording or type the message if it keeps failing.
- **It worked until your system's Python was upgraded.** Set up faster-whisper, Vosk or Piper
  again: delete the app's folder, and repeat its commands.

**How it works:** [voice notes in the runbook](messaging-runbook.md#voice-notes) · **Every setting:** [environment.md](environment.md)
