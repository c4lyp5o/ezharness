# ezharness

ezharness is an AI assistant that does things on your computer, not only talks about them. Give it a folder and a
task, in your own words. It reads and writes files, runs commands and reads web pages, and tells you when it's done.

You choose the AI model that does the thinking: OpenAI, Anthropic, OpenRouter, one on your own computer, and many others.

> Make a one-page website for my bakery, with our opening hours.

> Why does the build fail? Fix it, and run the tests.

> Read the notes in this folder, and list what I still have to do.

## What it does

- **Works in one folder.** You pick it. A [sandbox](#confinement) keeps its commands out of the rest of your files.
- **Finishes long tasks by itself.** A [safety check](docs/auto-mode.md) answers for you when something is risky. Or let it [ask you](#modes) each time.
- **Remembers.** Go on with an old conversation, or ask what you said before. [Memory](docs/native-memory.md)
- **Is yours.** Give it a name, a way of talking and a language. [Make it yours](#make-it-yours)

These are extras. Add them later, one at a time:

| You want to | Set up | It takes |
|---|---|---|
| message it from your phone, with voice notes and reminders | [Matrix chat](docs/messaging.md) | about 15 minutes, and a Matrix account for it |
| use it in your browser, not in a terminal | [the browser interface](docs/browser.md) | one command |
| let it use websites: open, click, fill in | [its own web browser](docs/web-browser.md) | a few minutes |
| let it use the apps on your Android phone | [phone use](docs/phone.md) | a few minutes, and the ezharness app |
| give it web search, PDFs, news or weather | [plugins](docs/plugins.md) | a minute each |

## Quick start

It takes about 10 minutes. You need:

- **a computer with Linux.** On Windows, follow [Use ezharness on Windows](docs/windows.md) instead: it's newer there, and less tested. It doesn't run on a Mac.
- **an AI model.** Step 3 shows where to get one. ezharness is free, but most providers charge for what it uses.

Type the commands in a terminal, as yourself, not as root.

### 1. Get ezharness

First install what it needs. On Ubuntu or Debian:

```sh
sudo apt install git python3 bubblewrap nano
```

On Fedora, use `sudo dnf install git python3 bubblewrap nano`. On Arch, use
`sudo pacman -S git python bubblewrap nano`. bubblewrap is the sandbox.

Then get ezharness and check your computer:

```sh
cd ~
git clone https://github.com/c4lyp5o/ezharness
cd ezharness
scripts/check.sh
```

You should see `Everything ezharness needs is here.` near the end.

**Does it say `blocked` under Recommended?** Ubuntu 23.10 and newer hold back the sandbox. Three commands fix that:
[the sandbox](docs/install.md#the-sandbox).

### 2. Install

```sh
./install --download
```

You should see `Installed`. Close the terminal and open a new one, then check that it's there:

```sh
ezharness --version
```

The download works on Ubuntu 22.04, Debian 12 and newer systems, on x86-64 and ARM64. On others, or to build it
yourself, see [Install](docs/install.md#2-install).

### 3. Connect a model

Choose one, and get its **key**, a kind of password for programs. A ChatGPT or Claude subscription doesn't come
with one: the key is paid for separately.

| Provider | Get a key | Find a model's ID |
|---|---|---|
| OpenAI | [API keys](https://platform.openai.com/api-keys) | [models](https://platform.openai.com/docs/models) |
| Anthropic (Claude) | [API keys](https://platform.claude.com/settings/keys) | [models](https://platform.claude.com/docs/en/about-claude/models/overview) |
| OpenRouter, for models of many companies | [API keys](https://openrouter.ai/settings/keys) | [models](https://openrouter.ai/models) |
| [ezllm](https://github.com/c4lyp5o/ezllm), your own gateway for many models | its dashboard, under **Connect** | its dashboard, under **Providers** |
| Ollama, on your own computer | none needed | [models that use tools](https://ollama.com/search?c=tools) |

**The provider gets what you write, and what the agent reads for your task.** With Ollama, it stays on your computer.

Make your settings file and open it. The file is private to you, because it holds your key.

```sh
cd ~/ezharness
mkdir -p ~/.ezharness
[ -e ~/.ezharness/.env ] || install -m 600 env.example ~/.ezharness/.env
nano ~/.ezharness/.env
```

The settings you need are at the top. Change them to the ones for your provider, with your own model ID and key.
A line that starts with `#` is off: remove the `#` to use it.

**OpenAI:**

```sh
EZHARNESS_MODEL=model-id
EZHARNESS_API_KEY=my-key
```

**Anthropic:**

```sh
EZHARNESS_MODEL=claude-model-id
EZHARNESS_PROVIDER=anthropic
EZHARNESS_API_KEY=my-key
```

**OpenRouter,** or another provider that says it's "OpenAI-compatible", with its own address:

```sh
EZHARNESS_MODEL=company/model-id
EZHARNESS_BASE_URL=https://openrouter.ai/api/v1
EZHARNESS_API_KEY=my-key
```

**ezllm:**

```sh
EZHARNESS_MODEL=model-id
EZHARNESS_BASE_URL=http://127.0.0.1:20129/v1
EZHARNESS_API_KEY=my-ezllm-key
```

You then see what each turn costs, and ezllm can go on with another model when one reaches its
limit. [What you get on ezllm](docs/environment.md#on-an-ezllm-gateway)

**Ollama:**

```sh
EZHARNESS_MODEL=model-id
EZHARNESS_BASE_URL=http://localhost:11434/v1
EZHARNESS_AI_CONTEXT=64k
```

Ollama also has to give the model that much room: set its
[context length](https://docs.ollama.com/context-length) to 64000 or more. Small models often can't do an agent's work.

Save with Ctrl+O and Enter, and leave with Ctrl+X. All model settings are in [Model settings](docs/environment.md#model).

### 4. Check the connection

Make a folder for your first try, and check from there. This sends one short request to your model.

```sh
mkdir -p ~/my-first-project
cd ~/my-first-project
ezharness doctor --check-model
```

You should see `ok` next to `model_connection`. Warnings about Matrix are fine: that's for the chat on your phone.

### 5. Give it a task

Start ezharness in the folder it should work in:

```sh
ezharness
```

Type this and press Enter:

```text
Make a very simple page about my town in index.html, from what you know. First ask me which town.
```

You should see its question. Answer it, and watch each step until it says it's done. That takes a minute or a few,
depending on your model. Your page is `~/my-first-project/index.html`: open it in your browser.

- **Esc** stops it. Then write what you want instead.
- **`/undo`** takes back the changes it made to files for your last message.
- **`/quit`** leaves. `ezharness -c` in the same folder goes on where you left off.
- **Only want it to look?** Press Shift+Tab until you see **PLAN** at the bottom.

### If something goes wrong

| You see | Do this |
|---|---|
| `ezharness: command not found` | Open a new terminal. Still there? Add `export PATH="$HOME/.local/bin:$PATH"` to the end of `~/.bashrc`, and open another one. |
| `ezharness is not configured yet` | The model ID is missing. Do step 3. |
| `The provider denied access` or `HTTP 401` | The key is wrong, or it can't use that model. Copy it again. |
| `connection problem … retrying` | It can't reach the model. Check `EZHARNESS_BASE_URL`. For Ollama, check that it's running. Esc stops the waiting. |
| something else | Run `ezharness doctor`: each line says what's wrong and what to do. [Check your setup](docs/doctor.md) · [Install troubleshooting](docs/install.md#when-an-install-fails) |

## More ways to use it

### Use the browser interface

Run `ezharness web -C ~/code/my-app` and open the `open.html` file printed in
your terminal. It starts only when you run that command and defaults to **Ask**
mode. To use it from another device on a trusted network, add
`--listen 0.0.0.0:8765`. To put it behind an HTTPS reverse proxy, set
`--public-origin` to the public HTTPS address. [Browser guide](docs/browser.md)

### Without the terminal app

One prompt, one answer: the reply goes to stdout, and the activity to stderr.

```sh
ezharness -p "why does the build fail?"
git diff | ezharness -p "review this change"
ezharness -c -p "now add a test for it"
```

`-c` continues the last session. In `-p` mode you are the one it would ask, so it does the
work in auto mode and its safety check answers for you. Admin commands like `sudo` or `docker compose up`
don't run. With `--mode ask`, anything that would
need approval is skipped and the model is told why. `--yes` approves everything.

### Options

| flag | |
|---|---|
| `-p, --print` | one prompt, no UI |
| `-C, --workspace DIR` | the folder to confine the agent to (default: current folder) |
| `-m, --model NAME` | model id |
| `--mode auto\|ask\|plan` | starting mode |
| `-c, --continue` | resume the latest session in this workspace |
| `-r, --resume [ID]` | resume by id, prefix or list number (no id: picker) |
| `--sandbox auto\|bwrap\|landlock\|off` | sandbox backend (default `auto`) |
| `--yes` | with `--print`: approve everything (alias `--approve-all`) |
| `--full-access` | no sandbox, approvals, safety check or workspace limits ([full access](#give-the-agent-full-access)) |
| `--no-mouse` | keep native text selection (no wheel scrolling) |

Other commands include `ezharness sessions` (your past sessions), `ezharness jobs`
([reminders and jobs](docs/messaging-runbook.md#scheduled-jobs)), `ezharness send` and `ezharness tell`
([files and tasks from other programs and agents](docs/other-agents.md)), `ezharness web` ([browser](docs/browser.md)),
`ezharness gateway` ([messaging](#messaging-matrix)), `ezharness plugins`
([plugins](docs/plugins.md)), `ezharness memory` ([memory](docs/native-memory.md)),
and `ezharness voice` ([voice notes and replies](docs/voice.md)).

## Using the TUI

| key | |
|---|---|
| Enter | send. While the agent works, the message is queued and handed to it at its next step |
| Alt+Enter · Ctrl+J · trailing `\` | new line |
| Shift+Tab | cycle mode: auto → ask → plan |
| Esc | stop the running task or deny an open approval. Press twice to clear the input |
| Ctrl+C | interrupt, or clear the input, or press twice to quit |
| ↑ ↓ | prompt history (Ctrl+P / Ctrl+N) |
| PgUp PgDn · mouse wheel | scroll (Ctrl+Home / Ctrl+End jump to either end) |
| Ctrl+O | expand tool output, full diffs and thinking |
| Ctrl+T | show or hide the task list |
| `!command` | run a shell command yourself (sandboxed). The agent sees its output with your next message |

When an action asks for approval, press **y** to allow it once or **n** to deny it.
Denial skips the requested action. Earlier changes stay in place. After stopping
a task, send a message to continue or change direction. Use `/resume` to reopen
a session after restarting ezharness.

**Commands** (type `/` to open the palette):

| group | commands |
|---|---|
| sessions | `/new` (`/clear`), `/resume`, `/sessions`, `/compact [focus]`, `/export [path]` |
| agent | `/mode`, [`/permissions`, `/yolo`](#give-the-agent-full-access), `/model` (lists the endpoint's models), `/effort` (minimal to max), `/think`, `/init` (writes AGENTS.md) |
| changes | `/undo`, `/diff` |
| self | `/memory [add\|rm\|search\|forget-id …]`, [`/soul [name NAME\|edit\|reload]`](#make-it-yours), `/skills [name]`, [`/plugins`](docs/plugins.md#later), `/todo`, [`/jobs`](docs/messaging-runbook.md#scheduled-jobs) |
| `/edit soul\|memory\|user\|global\|<file>` | open in `$EDITOR` |
| your own | [make a command](docs/plugins-runbook.md#commands-from-a-plugin) of a message you send often |
| other | `/cost`, `/status`, `/sandbox`, `/copy` (OSC 52), `/mouse`, `/help`, `/quit` |

### Modes

| mode | file edits | shell commands |
|---|---|---|
| **auto** (default) | run without asking | a [safety check](docs/auto-mode.md) answers instead of you about dangerous commands (`rm -rf`, any `git push`, `curl … \| sh`, …), new sites, and what leaves the sandbox. `sudo` and changes to services or containers always ask you. It goes on until the task is done. In chats other than your private one, these ask you |
| **ask** | each one asks, with a diff | commands that may make changes ask unless a session approval applies. Dangerous commands always ask |
| **plan** | refused, except notes in its scratchpad | read-only commands only; anything else asks, and admin commands are refused. When the plan is ready, you pick: start in auto mode, start in ask mode, or keep planning |

You can approve once, or decline and tell the agent what to do instead. If a shell command
offers "always allow", the approval covers later direct calls to the same program for this
session. To qualify, call the program directly by name. Chains, pipes, redirections, variable
expansions, command substitutions, environment prefixes, explicit paths, and common shell
wrappers need a one-time approval whenever the shell asks. "Always" grants never apply in plan mode.

### Check your Linux server

Ask for a health report in the terminal, local browser or verified private Matrix chat.
You can [approve service and container changes](docs/auto-mode.md#check-your-linux-server)
once or for the current session.

### Give the agent full access

Full access turns off the sandbox, approvals, the safety check and the workspace limits. The
agent can then read, change and delete anything your account can, run any command and reach
any site, and nothing asks first. A mistake, or instructions hidden in a web page or file it
reads, can do real damage, so use it on a machine or account you can afford to lose.

1. Type `/permissions full` in the terminal app. It shows the warning.
2. Type `/permissions full yes` to turn it on.

`/yolo` does the same in one step, without the warning.

You should see "Full access is **on**". It lasts until you type `/permissions off` or ezharness
restarts. Plan mode stays read-only, and it never applies in a chat that someone else is in.

Elsewhere:

- With `-p`, add `--full-access`.
- In the browser, choose **Full access** in the **Access** menu, then confirm.
- In your verified private chat, send `!permissions full`, then `!permissions full yes`. Or just `!yolo`.

## Make it yours

Your agent is called **Ez** until you give it another name. It works the same either way.

**Give it a name.** Type this in the terminal app:

```text
/soul name Nova
```

You should see `your agent's name is now Nova`. It's the name in the terminal app, and the agent knows it too. If you
chat with it on your phone, restart the gateway: its name in that chat changes as well.

**Tell it about you.** Say it in your own words, and it keeps a note for next time:

```text
Call me Kim. I'm new to programming, so explain things simply. Remember that.
```

`/memory` shows its notes, and `/edit user` opens what it knows about you.

**Change how it talks.** `/soul edit` opens `~/.ezharness/SOUL.md` in your editor. It's plain text: write who your
agent is, how it should sound, and in which language. Keep its name in the title, after the `#`. For example:

```md
# Nova

You are Nova, a patient teacher. You answer in Malay, in short sentences, and you like a small joke.
```

Save it, and it applies at once. To get Ez back, delete the file and start ezharness again.

A project can have its own persona: `/soul` shows where to put that file.

## Check the agent's work

Put a line like this in a project's `AGENTS.md` or `CLAUDE.md`:

```
Check: `cargo test --locked`
```

When the agent says it's done, ezharness runs that command itself. If it fails, the agent gets
the error and up to 3 tries to fix it. The answer then ends with how it went:

> ✅ `cargo test --locked` passed (12.0s)

| it ends with | because |
|---|---|
| ✅ … passed | the command succeeded |
| ❌ … fails, or still fails | the agent couldn't fix it, or ran out of tries or steps |
| ⚠️ … didn't finish | it took over 5 minutes, or you stopped it |
| ⚠️ … wasn't run | you declined it, a plugin stopped it, or commands are turned off |

- **Which check:** the nearest one above each file the agent edited. So every project in a
  workspace can have its own. Without such a line, nothing runs. In auto mode with nobody
  there to answer, the agent is then asked once to try its change itself, if it changed code
  and ran nothing after.
- **The line** holds nothing but `Check:` and the command in backticks. It can be a list item or bold.
  The first one in a file counts.
- **When:** after the agent edited files with its file tools, unless it already ran that exact
  command, in that folder, after its last change. Edits made only by commands (like `sed`)
  don't start it. Nor do the agent's own notes in its scratchpad.
- **Approvals:** the same as for any command of the agent's: sandboxed, and in ask mode it asks.
  With `--print`, a check that would ask isn't run, unless you add `--yes`.
- **The agent can't swap the check:** if it edits that line with its file tools, the new one counts from your next message.

## Confinement

What the agent can touch:

- **File tools** (read, write, edit, list, glob, grep, outline):
  - Every path resolves inside the workspace, and symlinks can't lead out of it.
  - `.git` internals are read-only.
  - Secret files (`.env`, `*.pem`, `*.key`, `id_*`, `.netrc`, `credentials.json`, …), and every
    file in a folder named `secrets`, are refused unless `EZHARNESS_READ_SECRETS=1`. A search
    skips them too. Commands can still use them.
  - The agent can't overwrite a file it hasn't read, or one that changed since it read it.
- **Shell, with bubblewrap** (preferred):
  - The whole filesystem is read-only.
  - `/home`, `/root`, `/mnt`, `/media`, `/run` (with Docker's and other services' sockets) and
    `/var/log` are replaced by empty, read-only mounts. Of `/run` it sees only the name
    resolver's settings, not its socket: a name lookup could carry data past the network wall.
  - Writable: the workspace, a `/tmp` of its own, and `~/.ezharness/cache`, which is used as
    `XDG_CACHE_HOME`.
  - Package caches (`~/.cargo/registry`, `~/.npm`, `~/go/pkg`, …) are its own, in
    `~/.ezharness/cache/home`, where the tools look for yours. Yours are only yours: code in
    them runs when you build. So the first build in the sandbox downloads its packages again.
  - If you have [uv](https://docs.astral.sh/uv/) or [Bun](https://bun.sh), the agent can get Python and JavaScript
    packages. They're kept in that cache for next time, apart from your own.
    [Versions less than 7 days old are skipped](docs/environment.md#packages).
  - Toolchains in your home (`~/.cargo/bin`, `~/.rustup`, `~/.nvm`, `~/.local/bin`, …) and
    `~/.gitconfig` are mapped in read-only, and so is the folder of a `node`, `npm` or `uv` that
    `~/.local/bin` links to.
  - The workspace's `.git` stays read-only. In folders that you picked, commits work, but git's settings
    and hooks stay read-only.
  - Each command runs in its own session and PID namespace.
  - It asks you before it contacts a new site, and can't reach your own computer or network.
  - You can [let it use more folders, sites, or Docker](docs/environment.md#folders-sites-and-docker).
- **Shell, with Landlock** (fallback when bubblewrap isn't installed): writes are limited
  to the workspace, `/tmp`, `/var/tmp`, `/dev/shm` and its own package caches. Reads are limited
  to system folders (without `/var/log`) and toolchains. Landlock can't make `.git` read-only, hide
  the name resolver's socket, or end what a command leaves running. Use bubblewrap if you can.
- **No sandbox**: commands run with your permissions, so auto mode asks before each one.
  This is always so on [Windows](docs/windows.md).
  `/sandbox` shows exactly what applies on your machine.
- **Environment**:
  - Child processes never see `EZHARNESS_*`, API keys, or anything loaded from a `.env`.
  - Under a sandbox, the SSH agent, D-Bus and GPG agent variables are dropped too.
  - Commands get no TTY and are killed (with their whole process group) on timeout or
    interrupt.
- **Plugins**: what they run gets a tighter sandbox of its own, with only the access you approved.
  It needs bubblewrap ([what they can reach](docs/plugins-runbook.md#tools-from-a-plugin)).
  On Windows there's no sandbox for them: they run with all your rights, after a warning.
- **ezharness itself**:
  - It runs git in the same sandbox, with no network at all, since a repo's config can make
    git run programs.
  - A workspace's `.env` can't loosen any of this, or say where the conversation goes
    ([what it can set](docs/environment.md#what-a-workspace-can-set)). The gateway doesn't read
    its workspace's `.env` at all.
- **What it doesn't stop**:
  - In a project, the agent can change what git ignores, like `target/`, `node_modules/` and
    `.venv/`. Code there runs when you build or test it, and `git diff` doesn't show it.
    Rebuild from clean (`cargo clean`, a fresh `npm ci`) when you doubt what's there.
  - `web_fetch` reads any public page without asking, and what's in the address goes to that
    site. A page that fooled the agent could make it put something it read there.
  - It refuses to use its own home folder (`~/.ezharness`) as the workspace, except for the
    folder `workspace` in it.

## Messaging (Matrix)

Message your agent from your phone. `ezharness gateway` runs it in one project folder and
talks to you over end-to-end encrypted Matrix, with the same jail, sandbox and modes as
the terminal. It shows its progress live, and asks you in the chat before anything risky.

- **Set it up:** [Turn on messaging](docs/messaging.md). Eight steps, about 15 minutes.
- **How it behaves:** [messaging runbook](docs/messaging-runbook.md). It covers chat
  commands, who it listens to, approvals and rate limits.
- **Not working?** [Troubleshooting](docs/messaging-troubleshooting.md)
- **Another chat network:** connectors can be written in any language
  ([protocol](docs/connectors.md)).

## Where things live

```
~/.ezharness/                  (EZHARNESS_HOME)
  SOUL.md                      your agent's name and persona
  USER.md, MEMORY.md           user profile and global memory
  memory.sqlite3               your conversations, and what was learned from them
  memory-models/               optional search and learning models
  skills/<name>/SKILL.md       global skills
  history.jsonl                prompt history
  cache/                       caches for sandboxed tools
  connectors/matrix/           the bot's login, encrypted store, identity pins, downloads
  commands/<name>.md           your own commands
  plugins/<name>/              plugins
  plugin-store/                the plugin versions you approved, which are what runs
  plugins.json                 which plugins are on
  plugin-data/                 what their MCP servers and hooks keep
  backup/                      the password of your backups, and how the last one went
  voice.json                   the apps you chose for voice notes and replies
  .env, config.toml            global config
  projects/<name>/             one folder for each workspace
    MEMORY.md, SOUL.md         project memory, optional persona override
    instructions.md            your instructions for this workspace
    skills/                    project skills
    scratch/                   the agent's notes, files you sent from chat, saved tool results
    sessions/                  chats.json (chat → conversation), conversations from older versions
    jobs.json, reminders.json  scheduled jobs and reminders
    cards/                     the gateway's progress messages
    told/                      files and tasks from other programs, until the gateway takes them
    path                       which workspace the folder is for
```

A workspace's folder is named after its full path, with every character that isn't a
letter or a digit turned into `-`. For example, `/home/you/code/my-app` gets
`~/.ezharness/projects/-home-you-code-my-app/`. The workspace itself keeps only your files.
If you move or rename a workspace, it gets a new folder.

The agent can use the scratchpad and the skills there, and in your own chat or terminal
also the notes. Saved conversations, jobs and reminders stay out of its reach.

Long web and tool results return an excerpt and leave the rest in
`scratch/results/<session>/` of the workspace's folder, with up to 32 saved results per
session and about 3 MiB per result. Use `grep` or paged `read_file` to retrieve evidence. The
scratch files stay available on resume and can be removed when you no longer need them.

The system prompt also includes `AGENTS.md`, `CLAUDE.md` and `.cursorrules` from the
workspace, and the workspace folder's `instructions.md`, when present. It is built once per session so the provider's prompt
cache stays warm. Mode changes reach the model as short reminders instead.

## Configuration

Settings come from the environment, `.env` files (the workspace's, then
`~/.ezharness/.env`) and `~/.ezharness/config.toml`. Most setups only set these:

| Setting | What it is |
|---|---|
| `EZHARNESS_MODEL` | The model ID. The only one you must set. |
| `EZHARNESS_PROVIDER` | The API to use, `openai` or `anthropic`. Defaults to `openai`. |
| `EZHARNESS_BASE_URL` | Your endpoint’s base URL, if it differs from the provider default. |
| `EZHARNESS_API_KEY` | Its key. |

Every setting, its default, and which place wins:
[docs/environment.md](docs/environment.md). `env.example` and `config.example.toml` list
them with comments.

## Documentation

The docs describe the version they ship with. Coming from an older one? See
[upgrading](docs/upgrading.md).

| Document | Contents |
|---|---|
| [docs/install.md](docs/install.md) | Install, update, try a build on the side, roll back |
| [docs/windows.md](docs/windows.md) | Install and run ezharness on Windows, and what works differently there |
| [docs/browser.md](docs/browser.md) | Start the local browser interface, approve actions, and view artifacts |
| [docs/doctor.md](docs/doctor.md) | Check your setup, and what Doctor's report means |
| [docs/auto-mode.md](docs/auto-mode.md) | The three modes, and the safety check that answers for you in auto mode |
| [docs/messaging.md](docs/messaging.md) | Use ezharness from your phone over encrypted Matrix |
| [docs/messaging-runbook.md](docs/messaging-runbook.md) | Chat commands, approvals, scheduled jobs, who it listens to |
| [docs/other-agents.md](docs/other-agents.md) | Let a script, or another agent like Claude Code, send you a file or give your bot a task |
| [docs/messaging-troubleshooting.md](docs/messaging-troubleshooting.md) | The phone chat doesn't work: what the log says, what to do |
| [docs/phone.md](docs/phone.md) | Let your agent use the apps on your Android phone |
| [docs/web-browser.md](docs/web-browser.md) | Let your agent use web pages in a browser of its own |
| [docs/live-browser.md](docs/live-browser.md) | Watch that browser, stop your agent, or take over and sign in |
| [docs/native-memory.md](docs/native-memory.md) | What it remembers, and how to look up, correct or forget it |
| [docs/voice.md](docs/voice.md) | Voice notes and spoken replies, with apps on your own computer |
| [docs/search.md](docs/search.md) | Web search and reading pages |
| [docs/plugins.md](docs/plugins.md) | Add a plugin, and approve what it may do |
| [docs/plugins-runbook.md](docs/plugins-runbook.md) | Built-in plugins, and how plugins, hooks and MCP servers work |
| [docs/plugins-troubleshooting.md](docs/plugins-troubleshooting.md) | A plugin doesn't work: what to check |
| [docs/recovery.md](docs/recovery.md) | Nightly encrypted backups, and getting everything back |
| [docs/environment.md](docs/environment.md) | Every setting, its default, and which place wins |
| [docs/connectors.md](docs/connectors.md) | Write a connector for another chat network |
| [docs/upgrading.md](docs/upgrading.md) | What to do when you come from an older version |
| [bench/README.md](bench/README.md) | The benchmarks, and how to run them |
| [DEVELOPER.md](DEVELOPER.md) | Build, test, branches and releases, source map |
| [CHANGELOG.md](CHANGELOG.md) | What changed in each release |
| [AGENTS.md](AGENTS.md) | Rules for AI agents and maintainers working on ezharness |

## Development

[DEVELOPER.md](DEVELOPER.md) has the commands, the tests, the source map and how a release
is made. Found a security problem? [Report it privately](DEVELOPER.md#report-a-security-problem).

## License

[MIT](LICENSE)
