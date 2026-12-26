---
name: plugin-maker
description: Make an ezharness plugin, such as a tool, or a voice app (speech to text, or text to speech) from a program the user likes
---
# Make a plugin for ezharness

A plugin is a folder with a `plugin.json` and the programs it names. You write it in the
workspace and test it. **Only the user can turn it on**, in a terminal. Don't try to do that for
them, and don't edit anything in `~/.ezharness`.

1. Check what ezharness has already: `ezharness plugins` lists what comes with it. For voice
   that's `whisper`, `faster-whisper` and `vosk` (speech to text) and `piper` (text to speech).
   If one fits, tell the user to add that, and stop.
2. Ask which program they want, if they didn't say. Find out how it's run without a screen, and
   whether it works without internet. Voice apps must.
3. Make `my-plugin/plugin.json`. The folder has the same name as the plugin: lowercase letters,
   digits and dashes. Unknown fields are errors.
4. Write its program, with a `#!` line, and `chmod +x` it.
5. Test it (below). Don't say that it works unless you ran it.
6. Tell the user what to run (below). Say what you couldn't test.

## A voice app

```json
{"name": "my-voice", "version": "1.0", "description": "Read answers aloud with X", "speaker": "run.sh"}
```

| field | reads on stdin | writes to stdout |
|---|---|---|
| `"transcriber"`: speech to text | a recording, usually Ogg Opus, up to 2 minutes | only the words |
| `"speaker"`: text to speech | plain text, up to 1,200 characters | only the sound: WAV, MP3, Ogg or anything else FFmpeg reads |

A plugin can have one or both. It runs in a sandbox:

- No internet, no workspace, and 90 seconds at most. It can write in `/tmp`.
- It sees system programs in `/usr`, its own folder as `/plugin`, and two things that the user
  picks, read-only: `/voice/model` (a file or a folder), and their program, or its folder:
  `/voice/recognizer` for a transcriber, `/voice/program` for a speaker.
- It gets no settings but `EZHARNESS_PLUGIN_MY_VOICE__*` from `~/.ezharness/.env`.
- Errors go to stderr, with an exit code other than 0. For a speaker, the gateway's log shows them.

Take the paths from variables, so that you can test it here:

```sh
#!/bin/sh
set -eu
model=${TEST_MODEL:-/voice/model}
program=${TEST_PROGRAM:-/voice/program}
exec "$program" --model "$model" --output -
```

If a program only takes files, use `mktemp -d` and `cat`. If it's in Python, the user makes an
environment from the system's Python (`uv venv --python /usr/bin/python3 FOLDER`), picks that
folder, and the first line is `#!/voice/program/bin/python -I`. Programs and models can't stay in
the workspace: suggest `~/.local/share/ezharness-voice/`.

## A tool

```json
{"name": "my-tool", "version": "1.0", "description": "X", "tools": [{
  "name": "look", "description": "What it does, in at most 100 characters", "run": "look.py",
  "input": {"type": "object", "properties": {"q": {"type": "string", "description": "…"}}, "required": ["q"]},
  "access": "none", "timeout": 30}]}
```

It gets its input as JSON on stdin, and what it prints goes to you. `access` is `none`, `workspace`
(read), `write`, `network`, or a list of those. Ask for as little as it needs. Keys go in
`~/.ezharness/.env` as `EZHARNESS_PLUGIN_MY_TOOL__API_KEY`: the user puts them there, never in chat.
`ezharness plugins new NAME` makes an example.

## Test it

- The manifest: `EZHARNESS_HOME=$(mktemp -d) ezharness plugins add ./my-plugin`. It's right if that
  lists what the plugin adds. It always ends with "run this in a terminal", which is fine.
- A transcriber: `TEST_MODEL=… ./run.sh < clip.ogg`.
- A speaker: `echo "Hello there." | TEST_MODEL=… ./run.sh > out; ffprobe out`.
- Try empty input and broken input too. It shouldn't hang.

## What to tell the user

Give them these to run in a terminal, with the real paths:

```sh
ezharness plugins add /full/path/to/my-plugin    # shows what it adds, and asks
ezharness voice                                  # voice apps: choose it, and give its files
systemctl --user restart ezharness-gateway       # voice apps, if the gateway runs as a service
```

Ask them to read the files before they say yes. After any change to the files, they `add` it again.
