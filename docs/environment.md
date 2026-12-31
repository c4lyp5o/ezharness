# Change your settings

Find a setting and see where to put it. Most settings work in either an environment file or `config.toml`. Restart ezharness or the gateway after you make a change.

## Where to put them

- **`~/.ezharness/.env`**: your API key, and anything else you like. Make it readable only
  by you: `chmod 600 ~/.ezharness/.env`. `env.example` in the ezharness folder lists the settings
  with comments.
- **`~/.ezharness/config.toml`**: optional, and easier to read. Start from
  `config.example.toml` in the ezharness folder. It can't hold keys or passwords.

```toml
[model]
name = "gpt-5"
context = "200k"

[gateway]
allow = ["@you:example.org"]
```

Most setups only need these:

- **`EZHARNESS_MODEL`**, **`EZHARNESS_PROVIDER`**, **`EZHARNESS_BASE_URL`**, and
  **`EZHARNESS_API_KEY`** select the model, API, address, and key.
- **`EZHARNESS_AI_CONTEXT`**: the model's context window, if it isn't 200k. On
  [ezllm](#on-an-ezllm-gateway), leave it out: ezharness uses the window ezllm has for the model.
- **`EZHARNESS_GATEWAY_ALLOW`**: your Matrix ID, for [messaging](messaging.md).

## Which one wins

When a setting is in several places, the first one wins:

1. a command-line option, such as `--mode`
2. the real environment (your shell, the systemd service)
3. the workspace's `.env`, for [some settings](#what-a-workspace-can-set). Not for the gateway,
   or any workspace in `~/.ezharness`
4. `~/.ezharness/.env`
5. `~/.ezharness/config.toml`
6. `.env` files in parent folders: only while no model is set, with the workspace's limits

`/status` shows which files were read, next to **settings from**.

Commands the agent runs never see any `EZHARNESS_*` variable, or a key that came from a
`.env` file.

## What a workspace can set

The agent can write in the workspace, and a repo you cloned comes with its own files. So
a workspace's `.env` can set only:

- the model settings under [Model](#model), except for the provider, address, and key
  (`EZHARNESS_PROVIDER`, `EZHARNESS_BASE_URL`, `EZHARNESS_API_KEY`, `OPENAI_API_KEY`,
  `ANTHROPIC_API_KEY`)
- the terminal settings: everything under [Terminal](#terminal)
- `EZHARNESS_NO_RUN_COMMANDS=1`, `EZHARNESS_WEB=0`, `EZHARNESS_SANDBOX_NET=0` and
  `EZHARNESS_LOOK_BACK_AFTER=0`, which only take something away

The provider, address, and key decide where your conversation goes, with the agent's notes about
you. The agent's commands can write a `.env` in the workspace, and the next start would
follow it. For a project with its own endpoint, set these in your shell or in `~/.ezharness/.env`.

The gateway doesn't read its workspace's `.env` at all: that folder is only the agent's.

Other `EZHARNESS_*` variables there are ignored, with a message at startup. Variables that
aren't ezharness's are left alone.

## When a setting does nothing

- **`ignored … in …/.env: a workspace can't change that`**: move it to
  `~/.ezharness/.env`.
- **No message?** It may be set in a place that wins. Check the list above.

ezharness doesn't start when something in `config.toml` is wrong, because running without
it could mean less confinement than you asked for:

- **`unknown setting … in […]`** or **`unknown section […]`**: a typo. The message lists
  the names that exist.
- **`… must be …`**: the value has the wrong form, such as `"true"` in quotes instead of
  `true`.
- **`keys and passwords don't go in this file`**: move it to `~/.ezharness/.env`.
- **`line 3: …`**: that line isn't valid TOML.

## Model

In `config.toml`: `[model]`

| variable | `config.toml` | default | |
|---|---|---|---|
| `EZHARNESS_MODEL` | `name` | — | model id (**required**) |
| `EZHARNESS_PROVIDER` | `provider` | `openai` | `openai` for Chat Completions or `anthropic` for Messages |
| `EZHARNESS_BASE_URL` | `base_url` | Provider default | `https://api.openai.com/v1` or `https://api.anthropic.com/v1`. Include the API version path if your endpoint uses one. |
| `EZHARNESS_API_KEY` | — | Provider key | Falls back to `OPENAI_API_KEY` or `ANTHROPIC_API_KEY` for the chosen provider. |
| `EZHARNESS_AI_CONTEXT` | `context` | `200k`, or ezllm's | context window (`128k`, `1m`, …). Unset on an ezllm gateway, it is the one ezllm has for the model |
| `EZHARNESS_AI_COMPACT_AT` | `compact_at` | `90%` | compact the history at this share of the window |
| `EZHARNESS_REASONING_EFFORT` | `reasoning_effort` | model default | `minimal` · `low` · `medium` · `high` · `xhigh` · `max` (`/effort`, `!effort` on the phone, or **Effort** in the browser). If an OpenAI-compatible model refuses a level, it uses the next one down and says so |
| `EZHARNESS_TURN_BUDGET_TOKENS` | `turn_budget_tokens` | unset | estimated input plus output budget per turn. Interactive sessions can approve an extension |
| `EZHARNESS_JOB_BUDGET_TOKENS` | `job_budget_tokens` | `150000` | the same for each run of a [scheduled job](messaging-runbook.md#scheduled-jobs). When it's nearly used up, the job sends what it has |
| `EZHARNESS_MAX_OUTPUT_TOKENS` | `max_output_tokens` | unset | cap on reply tokens, thinking included. Anthropic defaults to 64000 in chat, and 16000 with a turn budget or for one-off requests. OpenAI-compatible endpoints choose their own |
| `EZHARNESS_MAX_STEPS` | `max_steps` | `200` | tool rounds per turn before the agent must wrap up |
| `EZHARNESS_TIMEOUT_SECS` | `timeout_secs` | `600` | how long the model may stay silent |
| `EZHARNESS_PROMPT_CACHE` | `prompt_cache` | on | reuse the unchanged start of each request: a stable `prompt_cache_key` for OpenAI-compatible endpoints, `cache_control` for Anthropic |
| `EZHARNESS_STREAM_USAGE` | `stream_usage` | on | ask for token usage in the stream |

Set the provider, base URL, and key in your shell or in the trusted profile.
In `config.toml`, use `[model]` for the provider, model name, and base URL.
Keep keys in your shell or `~/.ezharness/.env`.

The base URL ends before the operation. With the defaults, ezharness sends
`openai` requests to `/v1/chat/completions` and `anthropic` requests to `/v1/messages`.
If you switch providers, check any base URL you previously set. The browser
uses the same model settings as the terminal.

Reasoning effort goes to Anthropic as `output_config.effort`, where `minimal` becomes `low`.
The stream usage toggle applies to OpenAI-compatible requests. Anthropic streams include
token usage automatically.

Anthropic caches only when asked, so with `prompt_cache` on, each chat request asks it to.
Cached input costs about a tenth of new input. Writing it to the cache costs a quarter more,
once.

The turn budget can be set from the shell or trusted home settings. It covers model
calls, retries, delegates and compaction. The harness reserves an input estimate and
the reply allowance before each request, then settles against provider usage when
reported. Requests with missing usage retain their estimate. Print mode saves the
session and stops when the next request would exceed its allowance.

### On an ezllm gateway

When `EZHARNESS_BASE_URL` points at [ezllm](https://github.com/c4lyp5o/ezllm) 2.7 or
newer, ezharness asks it about your model once at startup. You set nothing for this.

- **Context window**: the one the ezllm operator set for the model, unless you set
  `EZHARNESS_AI_CONTEXT`.
- **Effort**: a level the model takes, the nearest one to yours. `/status` and `!status`
  show it when it isn't yours, such as `medium (sends low)`.
- **Status**: `/status` and `!status` name the gateway and your API key's name on it, such
  as `ezllm 2.7.0 · key acme`.
- **Requests**: each one names ezharness and the conversation, so ezllm's dashboard can
  group them. An error shows ezllm's call id, such as `(ezllm call c_8f3a…)`; search for
  it on the Requests page.
- **Cost**: each turn ends with what it cost on ezllm, and `/cost` shows the
  conversation's total.
- **Spending cap**: if the API key has a cap and less than three steps like the last one
  are left, you are warned. With nobody there to raise it, the agent wraps up instead,
  so the work stops between steps and not halfway.

Any other endpoint gets one short request at startup, and nothing else changes.

## Browser

Start the local interface with `ezharness web -C DIR`. The command chooses a
local port and prints the path to its private launcher. It accepts the usual
`--model`, `--mode`, and `--sandbox` options. The initial mode is Ask.
[Browser guide](browser.md)

| variable | `config.toml` | default | |
|---|---|---|---|
| `EZHARNESS_WEB_ACCESS_KEY` | | random key at startup | Optional fixed access key with 64 random hexadecimal characters. Set it in the shell or the profile's `.env`. Restart the browser server to change it. |

`EZHARNESS_WEB` and `EZHARNESS_WEB_LOCAL` control the agent's web tools.
The `ezharness web` command controls whether the browser server starts.

## Agent and confinement

In `config.toml`: `[agent]` and `[sandbox]`

| variable | `config.toml` | default | |
|---|---|---|---|
| `EZHARNESS_CHECKER_MODEL` | `agent.checker_model` | the chat's model | the model for the [safety check](auto-mode.md) of auto mode |
| `EZHARNESS_NO_RUN_COMMANDS` | `agent.run_commands` (the opposite) | unset | `1` removes the shell tool, plugin tools, MCP servers and hooks; in `config.toml`, `run_commands = false` does |
| `EZHARNESS_READ_SECRETS` | `agent.read_secrets` | off | `1` lets file tools read `.env`, keys, …, and files in a folder named `secrets` |
| `EZHARNESS_WEB_LOCAL` | | off | `1` lets `web_fetch` open pages on your own network, like `localhost` |
| `EZHARNESS_WEB` | `agent.web` | on | `0` removes `web_fetch`, and stops plugin tools and MCP servers that use the network |
| `EZHARNESS_LOOK_BACK_AFTER` | `agent.look_back_after` | `20` | in auto mode, after a turn with this many tool calls, at least one of which changed something or ran a command, the agent is asked, unseen, whether a skill should keep something it worked out. One to four more requests, mostly cached. `0` turns it off |
| `EZHARNESS_SANDBOX` | `sandbox.folders` | — | [folders outside the workspace](#folders-sites-and-docker) that the agent may read and change (`:`-separated, `;` on Windows; a list in `config.toml`) |
| `EZHARNESS_SANDBOX_BACKEND` | `sandbox.backend` | `auto` | `bwrap` · `landlock` · `off`. `EZHARNESS_SANDBOX` takes these words too |
| `EZHARNESS_SANDBOX_NET` | `sandbox.net` | on | `0` cuts network access for commands (bwrap), and stops plugin tools and local MCP servers that use the network |
| `EZHARNESS_SANDBOX_SITES` | `sandbox.sites` | — | [sites](#folders-sites-and-docker) that commands may use without asking (`,`-separated; a list in `config.toml`) |
| `EZHARNESS_SANDBOX_OUTSIDE` | `sandbox.outside` | off | `1` lets the agent ask to run a command [outside the sandbox](#folders-sites-and-docker) |
| `EZHARNESS_TODAY` | — | the clock | the day the agent is told it is, in seconds since 1970. For benchmarks. Only in the real environment |
| `EZHARNESS_HOME` | — | `~/.ezharness` | home folder: soul, memory, skills, plugins, the bot's login. Only in the real environment |

### Folders, sites and Docker

```toml
[sandbox]
folders = ["~/workspace"]
sites = ["github.com"]
outside = true
```

- **`folders`:** folders outside the workspace, for both the agent's file tools and its commands.
  - Commands can commit in the git projects there, but not change git's settings and hooks, since git runs
    those outside the sandbox too. A project that has a hidden file in git can't be committed to.
  - Files that look like secrets by name (`.env`, keys), and folders like `.ssh` and `.ezharness`, stay
    hidden. Passwords inside other files don't, and a file there is yours to run later, so pick with care.
  - Your whole home folder can't be picked, as ezharness's own logins are in it.
- **Sites:** with bubblewrap, a command that contacts a site asks you first. **y** lasts for this chat, and
  **a** is for good (it's kept in `~/.ezharness/allowed-sites`). After a **n**, that command can't ask again.
  - Package downloads don't ask: PyPI, npm, crates.io and Go's module proxy. `sites = ["*"]` never asks.
  - Your own computer and network are always out of reach, like a database on `localhost`.
  - A program that doesn't use `HTTPS_PROXY` gets no network. Plugins and `web_fetch` don't ask.
  - It stops a program that sends your files to a site you didn't expect. It can't see what's sent to
    one you allowed, and npm also takes uploads.
- **`outside`:** the agent can ask to run a command with all your permissions, such as Docker. You see the
  exact command, and it asks **every** time, unless you answer **s** to a Docker command. In [auto mode](auto-mode.md), a safety check
  answers, except for `sudo` and changes to services or containers: those always ask you. Say yes only if you know what it does: Docker can change
  anything on the computer.

### Packages

The agent gets missing packages with [uv](https://docs.astral.sh/uv/) (Python) or
[Bun](https://bun.sh) (JavaScript), if you have them. A package can do what any command can: read
and change the workspace, and use the sites you allowed. Bad versions tend to be found within days, so those
from the last 7 days are skipped. You aren't asked first, and the agent could get around it: it's a
precaution, not a lock.

- **Python:** set `UV_EXCLUDE_NEWER` where ezharness starts, such as `3 days`.
- **JavaScript:** edit `~/.ezharness/bunfig.toml`. This needs bubblewrap.

Downloads are in `~/.ezharness/cache`. To get the space back, delete that folder while nothing is
running.

## Memory

In `config.toml`: `[memory]`. See [memory](native-memory.md).

| variable | `config.toml` | default | |
|---|---|---|---|
| `EZHARNESS_MEMORY_LEARN` | `learn` | `local` | `chat` lets the chat model learn facts from finished turns. `local` uses the local learning model, if it's installed. Not in a workspace's `.env` |

## Terminal

In `config.toml`: `[terminal]`

| variable | `config.toml` | default | |
|---|---|---|---|
| `EZHARNESS_SHOW_THINKING` | `show_thinking` | on | show reasoning (`/think` toggles) |
| `EZHARNESS_MOUSE` | `mouse` | on | mouse-wheel scrolling (`/mouse` toggles) |
| `EZHARNESS_COLOR` | `color` | auto | `256` forces the xterm-256 palette |
| `NO_COLOR` | | unset | any non-empty value turns colors off in the terminal app, for light themes or if you need your terminal's own colors |

## Messaging

In `config.toml`: `[gateway]` and `[matrix]`. What these change:
[messaging runbook](messaging-runbook.md#who-it-listens-to).

| variable | `config.toml` | default | |
|---|---|---|---|
| `EZHARNESS_GATEWAY_ALLOW` | `gateway.allow` | — | Matrix IDs that may talk to the agent, comma-separated (a list in `config.toml`). **Required** for `gateway` |
| `EZHARNESS_GATEWAY_STEPS` | `gateway.steps` | `card` | `thread` also posts each finished step in a thread under the progress card ([steps](messaging-runbook.md#the-progress-card)) |
| `EZHARNESS_GATEWAY_CONNECTOR` | `gateway.connector` | `ezharness-matrix` next to `ezharness`, else on `PATH` | connector program, or `plugin:NAME` for a [plugin's](plugins.md) (also `--connector`) |
| `EZHARNESS_MATRIX_ALLOW_UNENCRYPTED` | `matrix.allow_unencrypted` | off | `1` accepts messages in unencrypted rooms |
| `EZHARNESS_MATRIX_REQUIRE_VERIFIED` | `matrix.require_verified` | off | `1` accepts only users you verified with emojis |
| `EZHARNESS_MATRIX_TRUST_REACTIONS` | `matrix.trust_reactions` | off | `1` lets a ✅ reaction approve, trusting your homeserver |
| `EZHARNESS_MATRIX_LOG` | `matrix.log` | `warn` (`error` for commands you run) | the connector's log filter: `info`, `debug`, … |
| `EZHARNESS_MATRIX_PASSWORD` | — | — | the bot's password for a scripted `ezharness-matrix login`; never passed to the running bridge |

The `EZHARNESS_MATRIX_*` switches take `1`, `true`, `yes` or `on`; in `config.toml`, `true`
or `false`. The commands you run yourself (`ezharness-matrix login`, `verify`, …) read only
the real environment.

Voice notes and spoken replies are off until you choose apps with `ezharness voice`, which keeps the choice in
`~/.ezharness/voice.json`. For the spoken language, Whisper uses
`EZHARNESS_PLUGIN_WHISPER__LANGUAGE`, and faster-whisper `EZHARNESS_PLUGIN_FASTER_WHISPER__LANGUAGE`.
Both default to `auto`. A Vosk model has just one language. [Voice notes](voice.md)

Scheduled jobs use the gateway's model and approved search plugins. Set the time and fixed UTC
offset in the chat command. Each workspace's schedules are in `jobs.json` in its folder in
`~/.ezharness/projects/`; the home must be outside the workspace. [Scheduled jobs](messaging-runbook.md#scheduled-jobs)

## Plugins

A plugin gets its own settings and no others: those that start with `EZHARNESS_PLUGIN_`, its name in
capitals (with `_` for `-`), and **two** underscores. They go in `~/.ezharness/.env`, not in a
workspace's. For the [plugins that come with ezharness](plugins-runbook.md#plugins-that-come-with-ezharness):

| variable | |
|---|---|
| `EZHARNESS_PLUGIN_TAVILY__API_KEY` | your Tavily key |
| `EZHARNESS_PLUGIN_FIRECRAWL__API_KEY` | your Firecrawl key |
| `EZHARNESS_PLUGIN_FIRECRAWL__URL` | only for a Firecrawl of your own: its address |
| `EZHARNESS_PLUGIN_DOCUMENTS__LANGUAGE` | the languages of scanned pages, for Tesseract: `eng` (default), `eng+msa`, … |
| `EZHARNESS_PLUGIN_FEEDS__URLS` | the feeds or sites you follow, with commas in between |
| `EZHARNESS_PLUGIN_FEEDS__LOCAL` | `1` lets it read feeds on your own network |
| `EZHARNESS_PLUGIN_WEATHER__PLACE` | the town you live in |
| `EZHARNESS_PLUGIN_MEM0__API_KEY` | your Mem0 key |
| `EZHARNESS_PLUGIN_MEM0__USER` | the Mem0 user your memories are under (default `ezharness`) |
| `EZHARNESS_PLUGIN_MEM0__URL` | another address of Mem0's platform API (default `https://api.mem0.ai`) |
| `EZHARNESS_PLUGIN_HINDSIGHT__URL` | your Hindsight server (default `http://localhost:8888`) |
| `EZHARNESS_PLUGIN_HINDSIGHT__API_KEY` | only if your Hindsight asks for one |
| `EZHARNESS_PLUGIN_HINDSIGHT__BANK` | the memory bank to use (default `ezharness`) |
| `EZHARNESS_PLUGIN_KOKORO__VOICE` | Kokoro's voice (default `af_heart`; others like `af_jessica`, `bf_emma`) |
| `EZHARNESS_PLUGIN_KOKORO__SPEED` | how fast it speaks, 0.5 to 2 (default 1) |
| `EZHARNESS_PLUGIN_KOKORO__LANG` | the language it reads in (default `en-us`; `en-gb`, `ja`, `cmn`, …) |
| `EZHARNESS_PLUGIN_KOKORO__SMALL_MEMORY` | `1` keeps it to about 450 MB instead of 890, and makes it about a third slower |

Other plugins: see their [tools](plugins-runbook.md#tools-from-a-plugin),
[MCP servers](plugins-runbook.md#logins) and [connector](plugins-runbook.md#connectors-from-a-plugin).
