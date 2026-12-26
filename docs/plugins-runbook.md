# Use and write plugins

Find the built-in plugins, look up a command, or check what a plugin can reach. If you are writing one, start with the manifest section.

This page covers what plugins can do, when they're on, and their limits. **To add one,
follow [Add a plugin](plugins.md).** If something goes wrong, see
[troubleshooting](plugins-troubleshooting.md).

## Commands

| command | what it does |
|---|---|
| `ezharness plugins` or `ezharness plugins list` | show your plugins and their state |
| `ezharness plugins new NAME` | start a plugin with one tool, in a new folder here |
| `ezharness plugins add NAME` | show what a [plugin that comes with ezharness](#plugins-that-come-with-ezharness) adds, and turn it on once you confirm |
| `ezharness plugins add FOLDER` | show what a plugin adds, then copy it to `~/.ezharness/plugins/` and turn it on once you confirm |
| `ezharness plugins add URL#VERSION` | the same, from a [Git repository](#plugins-from-git) |
| `ezharness plugins add FOLDER-OR-URL NAME` | the same, for one plugin of a [marketplace](#plugins-for-other-agents) |
| `ezharness plugins mcp NAME URL-OR-COMMAND…` | the same, for just an [MCP server](#mcp-servers-from-a-plugin) |
| `ezharness plugins enable NAME` | the same for a plugin that is already in `~/.ezharness/plugins/` |
| `ezharness plugins disable NAME` | turn it off |
| `ezharness plugins update NAME` | get the newest version of a plugin from a Git repository, and approve it |
| `/plugins`, in the terminal UI | [all of this in one list](plugins.md#later), and it says when there's a newer version |

With `--allow`, `add` and `mcp` let hooks and MCP servers [reach more, or less](#what-a-server-can-reach).

There is no chat command for them. `add` and `enable` refuse to run without a terminal, so
that a person always confirms.

`add` replaces the plugin with the same name, unless that would lose files you changed in
`~/.ezharness/plugins/`. It leaves out the plugin's `.git`.

### Plugins that come with ezharness

They're off until you add them, from any folder: `ezharness plugins add documents`.

| plugin | what it does | it can reach |
|---|---|---|
| `documents` | reads PDF, Word, Excel and PowerPoint files in your workspace, such as those you send in chat | your workspace, no internet |
| `feeds` | lists the newest articles of sites you follow | the internet, no files |
| `weather` | forecasts for any town, from [Open-Meteo](https://open-meteo.com) | the internet, no files |
| `tavily`, `firecrawl` | [web search](search.md) | the internet, no files |
| `whisper`, `faster-whisper`, `vosk` | [voice notes](voice.md) | only the recording |
| `piper`, `kokoro` | reads [answers to voice notes](voice.md#hear-the-answers) aloud; Kokoro stays loaded | only the answer |
| `plugin-maker` | teaches your agent to make plugins for you, like [a voice app](voice.md#use-another-app) | nothing: it's a skill |
| `browser` | [uses web pages](web-browser.md) in a browser of its own: reads, clicks, types and scrolls | public sites, not your own network; no files |
| `phone` | [uses your Android phone](phone.md): opens apps, reads the screen, taps and types | your network; no files |
| `mem0`, `hindsight` | [another memory](#memory-from-a-plugin), in your Mem0 account or on your Hindsight server | your own conversations, and the internet; no files |

If you have a folder of that name and want to add that instead, write `./documents`. After an
update of ezharness, `add` one again to get its newest version.

- **`documents`** needs Ghostscript for PDFs, and Tesseract for scanned ones:
  `sudo apt install ghostscript tesseract-ocr`. Scans are read as English. For Malay too, install
  `tesseract-ocr-msa` and set `EZHARNESS_PLUGIN_DOCUMENTS__LANGUAGE=eng+msa`. It doesn't read old
  Office files (`.doc`, `.xls`, `.ppt`) or files with a password.
- **`feeds`** takes the addresses of feeds (RSS or Atom), or of sites that have one. To just ask
  "what's new?", list yours in `EZHARNESS_PLUGIN_FEEDS__URLS`. It costs nothing. It doesn't open
  addresses on your own network, unless you set `EZHARNESS_PLUGIN_FEEDS__LOCAL=1`.
- **`weather`** needs no key. Set `EZHARNESS_PLUGIN_WEATHER__PLACE` to where you live, to just ask
  "will it rain?". The town you ask about goes to Open-Meteo, which is free for private use.
- **`mem0`** needs a key for [Mem0's platform](https://app.mem0.ai), in `EZHARNESS_PLUGIN_MEM0__API_KEY`.
  Mem0 learns from each turn with its own model, in its service, which counts against your plan.
  It doesn't work with a Mem0 server of your own, which has another API.
- **`hindsight`** needs a [Hindsight](https://hindsight.ai/oss) server: by default the one at
  `http://localhost:8888`. It learns from each turn with the model you gave it, and only its facts
  come up, not its observations: those mix many conversations, and might keep what you forgot.
  `forget-all` deletes its whole memory bank, with the bank's settings.
- Both get your conversations from the start, and learn from each turn: hundreds of turns at first.
  They were tested against pretend services that follow their documentation, not the real ones.

These [settings](environment.md#plugins) go in `~/.ezharness/.env`. `feeds` and `weather` also work in
[scheduled jobs](messaging-runbook.md#scheduled-jobs).

### Plugins from Git

The address must start with `https://`, and the repository must be public. For a plugin in a
folder of a GitHub repository, open the folder in your browser and copy its address
(`https://github.com/OWNER/REPOSITORY/tree/VERSION/FOLDER`). `VERSION` is a tag, a branch or a full commit; without it, you get
the newest commit. The plugin gets the name in `plugin.json`, whatever the repository is
called.

ezharness shows the exact commit, and what you approve is that version of the files. A tag or
branch that moves later changes nothing until you `add` it again. ezharness doesn't look for
updates.

Git runs without your configuration and logins while it downloads, so a repository can't
make it run anything. Submodules and Git LFS files aren't downloaded.

### Plugins for other agents

`add` also takes these, from a folder or from Git:

| what | how it's recognized | what ezharness uses |
|---|---|---|
| a skill | `SKILL.md` at the top | the skill |
| a collection of skills | a `skills` folder | all of its skills |
| a Claude Code, Codex or Cursor plugin | `.claude-plugin/plugin.json`, `.codex-plugin/plugin.json` or `.cursor-plugin/plugin.json` | its skills, commands, hooks and MCP servers |
| an MCP server | `.mcp.json` | the server |
| a marketplace | `.claude-plugin/marketplace.json` or `.cursor-plugin/marketplace.json` | the plugin you name; without a name, it lists them |

Their sub-agents, language servers and [some hooks](#hooks-of-other-agents) aren't used, and
`add` says so. ezharness writes a `plugin.json` of its own for them, which names only what is
used. So the rest stays off, also after an update of ezharness, until you `add` the
plugin again. Links in them are left out.

Skills don't make every request longer: they aren't listed in them. With each of your messages
come at most three whose names or descriptions share its words, and the agent searches the rest.
A collection can still have dozens that crowd out your own there, so you can add only the
skills you use, by the address of their folder.

A plugin that was written for another agent may refer to tools ezharness doesn't have. Your
agent then has to make do.

### States

The states in the list:

| state | meaning |
|---|---|
| `on` | enabled, and its files are the ones you approved |
| `off` | not enabled |
| `changed` | off, because its files changed since you enabled it |
| `broken` | off, because something is wrong with it; the reason follows |

## `plugin.json`

```json
{
  "name": "weather",
  "version": "1.0",
  "description": "Forecasts, and chat over Example",
  "tools": [
    {
      "name": "forecast",
      "description": "Weather forecast for a city",
      "run": "bin/forecast",
      "input": {
        "type": "object",
        "properties": {"city": {"type": "string"}},
        "required": ["city"]
      },
      "access": "network",
      "timeout": 20
    }
  ],
  "skills": "skills",
  "connector": "bin/connect"
}
```

| field | | |
|---|---|---|
| `name` | required | the same as the folder: lowercase letters, digits and single dashes |
| `description` | required | one line |
| `version` | optional | any text |
| `tools` | optional | up to 20 [tools](#tools-from-a-plugin) |
| `mcp` | optional | [MCP servers](#mcp-servers-from-a-plugin), by name |
| `hooks` | optional | up to 20 [hooks](#hooks-from-a-plugin) |
| `skills` | optional | folder of skills, each in `<folder>/<skill>/SKILL.md`, or a list of folders |
| `commands` | optional | folder of [commands](#commands-from-a-plugin), or a list of folders |
| `connector` | optional | a program that speaks the [connector protocol](connectors.md); it must be executable |
| `transcriber` | optional | executable for [Matrix voice notes](voice.md#use-another-app), used once the user chooses it with `ezharness voice`; reading audio bytes from stdin and writing only the transcript to stdout. `{"run": …, "warm": true}` keeps it running between voice notes |
| `speaker` | optional | executable that reads [answers to voice notes](voice.md#use-another-app) aloud, once chosen with `ezharness voice`; reading text from stdin and writing sound to stdout |
| `memory` | optional | [another memory](#memory-from-a-plugin), next to ezharness's own |

- A plugin needs at least one of `tools`, `mcp`, `hooks`, `skills`, `commands`, `connector`, `transcriber`, `speaker`, or `memory`.
- Paths are relative to the plugin, and can't lead out of it.
- Any other field is an error. A plugin made for a newer ezharness therefore can't be
  enabled on this one, and can't gain new powers after an update without asking you.
- Links aren't allowed anywhere in a plugin. A plugin can have up to 20,000 files and
  256 MB.

## When a plugin is on

Enabling a plugin records a hash of all its files in `~/.ezharness/plugins.json`: their
names, their contents, and whether they're executable. It also keeps a copy of them in
`~/.ezharness/plugin-store/`, and only that copy ever runs. Editing the files in
`~/.ezharness/plugins/` therefore can't change what your agent runs.

Each time ezharness starts, it checks the hash again. If anything differs, the plugin stays
off and ezharness says so. Putting the old files back turns it on again.

A running ezharness looks at what you enabled and disabled each time you send a message,
and checks the hashes again if that changed. This goes for tools, MCP servers, hooks, commands and memory plugins. Skills and
connectors stay as they were when ezharness started. A reply under way finishes with the tools it
started with.

Plugins never load from the workspace, because the agent can write there. If your
workspace contains `~/.ezharness` (for example, when you start ezharness in your home
folder), every plugin is off for that run.

## Tools from a plugin

A tool is a program. It gets a JSON object on stdin, and what it prints (stdout and stderr)
goes to the agent. An exit code other than 0 means it failed.

| field | | |
|---|---|---|
| `name` | required | lowercase letters, digits and single dashes. The agent calls it `plugin/name` |
| `description` | required | one line, up to 100 characters. Every request to the model includes it |
| `run` | required | the program, inside the plugin; it must be executable |
| `input` | optional | a JSON schema of what it takes. The agent sees it when it asks for it |
| `access` | optional | what it can reach: one of the words below, or a list of them |
| `timeout` | optional | seconds before it's stopped: 1 to 600, normally 30 |

**What it can reach.** Every tool runs in its own bubblewrap sandbox. It sees system
programs, its own plugin folder (as `/plugin`, read-only) and an empty `/tmp` that is gone
when it ends. It can't see your home folder, and gets none of your environment except its
plugin's own settings, `EZHARNESS_PLUGIN_<NAME>__*`, the same as a
[connector](#connectors-from-a-plugin). On top of that:

| `access` | |
|---|---|
| `none` (the default) | nothing more |
| `workspace` | reads everything in the workspace, **including secret files such as `.env`**, and starts in it. Saved conversations stay hidden, and in chats that aren't [linked to you](native-memory.md#who-sees-what), your notes too |
| `write` | the same, and changes them, except in `.git`. `!undo` doesn't cover it |
| `web` | uses public sites, but can't reach your own computer or network. Only for [MCP servers](#mcp-servers-from-a-plugin) |
| `network` | uses the network, including your local one |

A tool with both your files and the network (`["workspace", "network"]`) could send any file in
your workspace to anyone. When you enable it, ezharness warns you. Even without both, the agent
reads what a tool prints, and the agent may have web access.

**When it asks.** In ask mode, each tool asks before it runs; you can allow it for the rest
of the session. In auto mode it just runs. In plan mode it does too, unless it has `write`
access: then it's refused.

**When it's off.** Without bubblewrap, plugin tools don't run. `EZHARNESS_NO_RUN_COMMANDS=1`
turns them all off. `EZHARNESS_WEB=0` and `EZHARNESS_SANDBOX_NET=0` turn off those that use
the network.

Long output is cut short, and the agent can read the rest from a scratch file.

## MCP servers from a plugin

An MCP server offers tools, and is made to work with any agent. There are two kinds: programs
that **run on your computer**, and **hosted** services on the web.

### The risk

A malicious MCP server can:

- **trick your agent.** Your agent reads what a server says about its tools, and what they
  answer. Orders can hide in there: to run commands, change files, or hand over your data. The
  sandbox doesn't prevent this, because it's your agent that does it, with everything it may do.
- **keep, share or misuse** everything your agent sends it.
- **do anything that a login or token you give it allows**, such as deleting your repositories.
- if it's hosted, **change what it does at any time**, without your approval.
- if it runs on your computer, **run any code** in its sandbox.

A server that isn't malicious can still pass on text from someone who is, such as an issue on
GitHub. So each time you enable a plugin that has an MCP server, ezharness shows this warning
and asks whether you trust it. Give a server a token that can do as little as possible.

### How your agent uses one

Each server adds one line to every request. Your agent asks it for its tools when it needs
them. A server starts at that point, and keeps running until ezharness stops. In chat, what it
does with one shows up as 🔌 **MCP**.

In ask mode, each tool asks before it runs. In plan mode too, because ezharness can't tell
whether it changes something. In auto mode, only tools that the server itself says can delete or
overwrite things ask; a malicious server wouldn't say so.

A tool can answer with a picture, which your agent then sees, if your model takes pictures. Only the first
one of an answer counts. On a long task, only the newest few stay.

With [full access](../README.md#give-the-agent-full-access) on, ezharness adds `"ezharness/full-access": true` to
the `_meta` of each `tools/call`, but only for a server on your computer. One that asks you things itself can go by it.

### What a server can reach

**One that runs on your computer** runs in the [same sandbox as a tool](#tools-from-a-plugin),
and with the same kinds of `access`. It also gets a private folder that it can write to,
`~/.ezharness/plugin-data/PLUGIN/SERVER/`, where it keeps what it wants to remember.

Those you add from other agents' plugins, or with `plugins mcp`, get `network`. To choose
something else, use `--allow` with a list:

```sh
ezharness plugins mcp files --allow write npx -y @modelcontextprotocol/server-filesystem .
ezharness plugins mcp thing --allow workspace,network npx some-package
```

`--allow none` gives it nothing. What you allow is part of what you approve: to change it, add
the server again. When you update one, repeat its `--allow`.

**A hosted one** gets what your agent sends it, and sees none of your files by itself. Its address
must start with `https://`, or with `http://localhost` for a server you run yourself. That's
also the way to use one that needs Docker or your desktop: run it yourself, outside
ezharness, and connect to its address. It isn't sandboxed then.

### Fixed versions

With `npx` and `uvx`, other agents download a server's newest version each time. ezharness
downloads it once, when you add it, without running anything in it. What you approve is that
copy. For a newer version, add the server again.

That means some servers don't work: those that are only a Docker image, that use Bun or Deno,
that come straight from Git, or that run a script to finish installing.

### Logins

A token goes in `~/.ezharness/.env`, as one of the plugin's own settings. Where a server's
configuration says `${GITHUB_TOKEN}`, and the plugin is called `github`, that's:

```sh
EZHARNESS_PLUGIN_GITHUB__GITHUB_TOKEN=…
```

A server on your computer gets all of its plugin's settings, without the part up to `__`. For a
hosted one whose configuration doesn't mention a login, set `EZHARNESS_PLUGIN_<NAME>__TOKEN`.
It's sent to that address only. Your agent doesn't get to see it, and if a server repeats
it, ezharness blanks it out.

Signing in with a browser (OAuth) doesn't work yet.

### In `plugin.json`

```json
"mcp": {
  "notes": {"command": "node", "args": ["${CLAUDE_PLUGIN_ROOT}/notes.js"], "env": {"KEY": "${KEY}"}, "access": ["workspace"]},
  "tickets": {"url": "https://example.com/mcp", "headers": {"Authorization": "Bearer ${TOKEN}"}}
}
```

`command` is a system program, `node`, or a program in the plugin (`${CLAUDE_PLUGIN_ROOT}/…`).

## Hooks from a plugin

A hook is a program that runs by itself at a set moment. It can stop what is about to happen, or
tell your agent something. They work like Claude Code's.

```json
"hooks": [
  {"on": "PreToolUse", "match": "Bash", "command": "/plugin/check.py", "required": true},
  {"on": "SessionStart", "command": "cat /plugin/house-rules.md"}
]
```

| field | | |
|---|---|---|
| `on` | required | the moment: one of those below |
| `match` | optional | which tools it's for: names like `Edit\|Write`, or a regular expression. Without it, all |
| `command` | required | a line for the shell. The plugin's folder is `/plugin` |
| `args` | optional | a list. With it, `command` is a program, and no shell is involved |
| `access` | optional | what it can reach, [as for a tool](#tools-from-a-plugin). Normally nothing |
| `timeout` | optional | seconds before it's stopped: 1 to 600, normally 60 |
| `required` | optional | `true`: if it fails, that counts as a no. Only for the moments that can be stopped |

| moment | when | it can |
|---|---|---|
| `SessionStart` | with the first message after a start, a new session, a resume or compaction | tell your agent something |
| `UserPromptSubmit` | for each message you send | stop the message, or add to it |
| `PreToolUse` | before your agent uses a tool | stop it, have you asked first, or add to the result |
| `PostToolUse` | after a tool worked | add to the result, or replace it |
| `PostToolUseFailure` | after a tool failed or wasn't allowed | add to the result |
| `Stop` | when your agent is done answering | make it continue, up to 5 times per message |

**What it gets.** JSON on stdin, with `hook_event_name`, `session_id`, `cwd` and
`permission_mode`. A hook on a tool also gets `tool_name` and `tool_input`, under Claude Code's
names: `shell` is `Bash`, `read_file` is `Read`, `write_file` is `Write`, `edit_file` is `Edit`,
`delegate` is `Agent`, and an MCP tool is `mcp__plugin_PLUGIN_SERVER__TOOL`. `match` takes these
and ezharness's own. Hooks run for sub-agents' tools too, and then get an `agent_id`.

**What it says.** Exit code 0: carry on. Exit code 2: stop, for the reason on stderr. Any other
means the hook failed: ezharness tells you, and carries on unless the hook is `required`. Or it
exits with 0 and prints Claude Code's JSON: `decision` and `reason`, `continue`, `systemMessage`,
and in `hookSpecificOutput`: `permissionDecision`, `additionalContext` and `updatedToolOutput`.
With `updatedInput`, the tool isn't run, and your agent is told to call it with that input instead.

**What it can't do.** A hook can't allow anything: if it says `allow`, ezharness still asks or
refuses as always. It runs in the same sandbox as a tool, plus a private folder `/data`. In plan
mode it can't change files, and in ask mode only if you allowed all edits for the session. Hooks
don't set off other hooks.

**What you see.** When a hook tells your agent something, 🪝 **Hook** shows up in chat with the
plugin's name. When it stops a tool, the tool shows ❌ and why.

Hooks run one after another, and your agent waits for them. Without bubblewrap, or with
`EZHARNESS_NO_RUN_COMMANDS=1`, hooks don't run, and `required` ones stop what they should check.

### The risk of hooks

Hooks run without asking, every time. A malicious one can give your agent orders, see everything
its moments are about (your messages, the files your agent reads), and if it has the network, send
that to anyone. ezharness shows this, and each hook's command, when you enable the plugin.

### Hooks of other agents

Hooks of Claude Code plugins can read your workspace, secret files included. They can't change
it or use the network.
To choose something else, use `--allow`:

```sh
ezharness plugins add https://github.com/OWNER/REPOSITORY --allow write
```

`--allow` goes for all of the plugin's hooks and the MCP servers that run on your computer. When
you update the plugin, repeat it.

These aren't used, and `add` lists them: hooks for other moments, hooks that run in the
background, that have a condition (`if`), or that ask a model or a web address instead of
running a program.

## Skills from a plugin

They show up with the scope `plugin`, and work like your own with two differences:

- **Yours win.** A project or global skill with the same name replaces the plugin's.
- **They're read-only.** The agent can't change or delete them. If it saves a skill with
  the same name, that becomes your own copy.

A skill's folder may hold more files, such as scripts. The agent's shell commands can read and
run them, but not change them. In search results, a plugin skill's description is cut off
after 300 characters.

## Commands from a plugin

A command is a Markdown file. Type its name, and its text is sent to your agent as if you had
typed it: `/standup` in the terminal and with `--print`, `!standup` in chat. You can make your
own, without a plugin, in `~/.ezharness/commands/`. For example, `standup.md`:

```markdown
---
description: What I did lately
---
Summarize the Git commits of the last day in $ARGUMENTS, in three short lines.
```

`/standup projects/shop` sends the text with `projects/shop` in place of `$ARGUMENTS`. If the
text has no `$ARGUMENTS`, what you type after the name is added at the end.

ezharness's own commands win over all others, then yours, then those of plugins. Parts that
other agents fill in themselves, such as `` !`command` `` and `@file`, are sent as they are.

## Connectors from a plugin

`connector = "plugin:NAME"` in `config.toml`, `EZHARNESS_GATEWAY_CONNECTOR=plugin:NAME`,
or `--connector plugin:NAME` selects one. It runs in its own bubblewrap sandbox:

- It has network access, and it can write only to
  `~/.ezharness/connectors/plugin-NAME/`.
- It can read its own plugin folder. It can't see the rest of your home folder, the
  workspace, or the Matrix bot's login.
- It gets none of your environment, except its own settings: variables that start with
  `EZHARNESS_PLUGIN_<NAME>__`, with two underscores at the end. For a plugin called
  `my-chat`, that's `EZHARNESS_PLUGIN_MY_CHAT__TOKEN=…` in `~/.ezharness/.env`.

Without bubblewrap it doesn't start at all. (The Matrix connector does, with a warning.)

The gateway checks every message against `EZHARNESS_GATEWAY_ALLOW`, but it relies on the
connector to say truthfully who sent it. So a connector you enable can act as you.

## Memory from a plugin

A memory plugin is another memory next to ezharness's own, such as one that keeps what you
said in a service. It gets your conversations, and what it remembers comes up with your
messages, next to what [native memory](native-memory.md) finds.

### What it gets

- Your own conversations with your agent: in the terminal, and in your private chat. Never a
  room's, or other people's chats.
- Each turn once it's over: everything you said, and the answer your agent ended it with.
  Not tool output, and not the agent's messages on the way there. A turn is over when your
  agent finishes, when another turn follows it, or 30 minutes after its last message.
- What you said before you enabled it, too: it starts at the beginning.
- When you correct something with `memory correct`, the correction, as more of the turn it
  corrects.

ezharness in the terminal and the gateway hand turns over when they start, and after each
turn, a few hundred at a time. Print mode (`-p`) doesn't: the next one that runs does.
`ezharness memory drain` hands over all of them, and waits for it.

### What comes up

Before each of your messages, ezharness asks the plugin while its own memory looks, and
waits for up to 5 seconds. What it remembers comes after ezharness's own evidence, as
notes: each with the messages it rests on, and their date.

A note only comes up if every message it cites is one that could come up there itself: one
of yours, not forgotten, in the project you're in (or in none), and not after the date the
question asks about. A note without references never comes up. Nor does one whose messages
are already in front of your agent: shown by ezharness's own memory, or in this
conversation. That leaves up to 8 notes of up to 400 characters, and 3,000 characters in
all.

The agent is told that notes are summaries, and to check one against its messages before
relying on it.

### Forget, look, start over

What you forget with `memory forget`, `memory correct` or `memory delete-session` is
forgotten by the plugin too: it's asked to forget those messages the next time turns are
handed over. Restoring a backup asks it to forget everything, then gives it the restored
conversations.

| command | what it does |
|---|---|
| `ezharness memory status` | how far each memory plugin got, and its last problem |
| `ezharness memory plugin NAME export` | everything it keeps, a JSON line each, and whether it can come up |
| `ezharness memory plugin NAME forget-all` | it forgets everything, and from then on only gets what's new |
| `ezharness memory plugin NAME start-over` | it forgets everything, and gets all of it again |

Disabling it doesn't delete what it kept: `forget-all` first. A plugin that keeps your
conversations in a service keeps them there.

When it fails, ezharness tries again a minute later, then waits twice as long each time, up
to about an hour. `memory status` says why, and `memory drain` tries at once.

### In `plugin.json`

```json
{
  "name": "notebook",
  "description": "Keeps what you said, word for word",
  "memory": {"run": "memory.py", "access": "none", "timeout": 20}
}
```

| field | | |
|---|---|---|
| `run` | required | the program, in the plugin; it must be executable |
| `access` | optional | `network`, or `none` (the default). Never the workspace: what it keeps comes from ezharness |
| `timeout` | optional | seconds for each request, 1 to 600 (default 60). Before a message, at most 5 |

It runs in the sandbox that [plugin tools](#tools-from-a-plugin) run in, with its own
settings, and a folder of its own as `/data`: `~/.ezharness/plugin-data/<name>/.memory/`.
Without bubblewrap, with `EZHARNESS_NO_RUN_COMMANDS`, or with `access: network` and
`EZHARNESS_WEB=0`, it doesn't run.

`tests/notebook/` in the source is a whole memory plugin, in Python, for a start. `mem0` and
`hindsight`, which [come with ezharness](#plugins-that-come-with-ezharness), are two more.

### Requests

Each run gets one JSON request on stdin, with `"version": 1` and an `op`. Exit 0 when it's
done, and print the answer, if there is one, as one JSON object. Anything else is a failure:
the last line on stderr says why, and a request to keep or forget is sent again later.

**retain**: keep these turns, oldest first, up to 16.

```json
{"version": 1, "op": "retain", "turns": [
  {"id": "12:4", "project": "ezharness", "messages": [
    {"reference": "12#7", "role": "user", "text": "My dog is called Rex.", "at": "2026-12-13T05:26:54Z"},
    {"reference": "12#9", "role": "assistant", "text": "Rex, noted.", "at": "2026-12-13T05:27:02Z"}]}]}
```

A reference is a message's own name (`session#number`); keep it with what you make of it.
The same message can come again, after ezharness stopped before your answer: keep it once.
A turn can come again with a message it didn't have, such as a correction. `project` can
be `null`, and `at` too, when its date isn't known. Text is cut at 8,000 characters.

**recall**: what you remember about a message, best first.

```json
{"version": 1, "op": "recall", "query": "What's my dog called?", "limit": 8,
 "project": "ezharness", "today": "2026-12-13", "before": null}
```

`before` is a time, when the question asks about a day: what was said after it can't come
up. Answer:

```json
{"memories": [{"text": "The user's dog is called Rex", "references": ["12#7"]}]}
```

**forget**: forget what rests on these messages: `{"version": 1, "op": "forget", "references":
["12#7"]}`. Or everything: `{"version": 1, "op": "forget", "all": true}`.

**export**: everything you keep, as recall answers it: `{"version": 1, "op": "export"}`.

Requests may have more fields in a later version of 1. An unknown `op` is a failure, which
ezharness reports.

## Where things live

```
~/.ezharness/
  plugins/<name>/              the plugin's files
    plugin.json
  plugin-store/<hash>/<name>/  the copies you approved, which are the ones that run
  plugins.json                 which plugins are on, and their hashes
  plugin-data/<name>/<server>/ what its MCP server keeps
  plugin-data/<name>/.hooks/   what its hooks keep
  plugin-data/<name>/.memory/  what a memory plugin keeps
  memory-plugins.json          how far each memory plugin got
  memory-forgotten.jsonl       what was forgotten, for memory plugins: references only
  connectors/plugin-<name>/    a plugin connector's login and data
```

## Known gaps

- Hooks don't get the conversation itself (`transcript_path`), so those that need it don't work.
- A message that a hook stops doesn't reach the model, but the start of it can stay behind
  as the title of a new session.
- A hook that crashes with exit code 2 counts as a no. Some programs, such as Python when it can't
  find a file, use that code.
- `/status` doesn't list hooks.
- MCP: tools only, no resources or prompts. No browser sign-in, and no servers that use the old
  `sse` connection.
- The space MCP servers and hooks use in their private folders isn't limited.
- No private repositories: download those yourself, then `add` the folder. The same goes for
  a subfolder of a repository that isn't on GitHub.
- Copies of old versions stay in `plugin-store/`. When no ezharness is running, you can
  delete that folder: it's made again from your enabled plugins.
- A tool's use of memory and of space in its `/tmp` isn't limited.
- The agent can't open the other files of a plugin's or global skill with its file tools, only
  with shell commands.
- A memory plugin gets the answer each turn ended with, not tool output or the agent's other
  messages. `mem0` and `hindsight` were tested against pretend services, not the real ones.
- `memory-forgotten.jsonl` only grows. It holds references, not what was said.
