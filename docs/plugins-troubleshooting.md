# Fix a plugin problem

Start with the message from ezharness. Find it below and use the matching fix.

Setup: [Add a plugin](plugins.md). How it behaves: [runbook](plugins-runbook.md).

## Read the reason

```sh
ezharness plugins list
```

A plugin that isn't `on` says why. ezharness also says so when it starts: at the top of
the terminal UI, or in the gateway's log
(`journalctl --user -u ezharness-gateway -n 50`).

## It's on, but nothing changed

- **Restart.** Skills and connectors load when ezharness or the gateway starts. Tools only
  need a new message.
- **You have a skill with the same name.** Yours wins. `/skills` shows each skill's scope.
- **`plugin … is off here: it is inside the workspace`**: you started ezharness in a
  folder that contains `~/.ezharness`, such as your home folder. Start it in a project
  folder instead.

## `plugin … is off: its files changed since you enabled it`

You updated it, or something else changed it. Look at what changed, then run
`ezharness plugins enable NAME` again. If you don't know why it changed, don't enable it:
delete the folder and get the plugin again from where you found it.

## It can't be enabled

- **`no plugin "…" in ~/.ezharness/plugins`**: check the folder's name, and that it's
  directly inside `~/.ezharness/plugins/`.
- **`run this in a terminal, to confirm`**: run it yourself in a terminal, not from a
  script or through the agent.
- **`a plugin's folder name must be lowercase letters, digits and single dashes`**: rename
  the folder, and change `name` in `plugin.json` to match.
- **`plugin.json: its name is …, but its folder is called …`**: make them the same.
- **`plugin.json: unknown field …`**: a typo, or the plugin needs a newer ezharness.
- **`plugin.json: it adds nothing`**: it needs `tools`, `mcp`, `hooks`, `skills`, `commands`,
  `connector`, `transcriber` or `speaker`.
- **It added a different plugin than your folder**: the name is that of a
  [plugin that comes with ezharness](plugins-runbook.md#plugins-that-come-with-ezharness). For your
  folder, write `ezharness plugins add ./NAME`.
- **`Reading PDFs needs Ghostscript`**: run `sudo apt install ghostscript`. For scans, `tesseract-ocr` too.
- **`plugin.json: tool "…": … isn't an executable file`**: check the path in `run`, then run
  `chmod +x` on the file.
- **`couldn't download …`**: check the address. If it says `couldn't find remote ref`, check
  the tag or branch after the `#`; a short commit doesn't work, use the full one. Private
  repositories don't work: download it yourself, then `add` the folder.
- **`it isn't a plugin`**: none of the [formats ezharness knows](plugins-runbook.md#plugins-for-other-agents)
  is at the top. If the plugin is in a folder of a GitHub repository, open that folder in your
  browser and use its address.
- **`it only has …, which ezharness can't use yet`**: it's made for another agent, and has
  nothing that works here.
- **`say which one you want`**: it's a marketplace. Add one of the names it lists at the end.
- **`it has more than 20000 files`**: use the address of just the skill's or plugin's folder.
- **`… already exists, with files you haven't enabled`**: `add` would overwrite a plugin you
  changed or never enabled. Run `ezharness plugins enable NAME` to use those files, or
  move that folder out of `~/.ezharness/plugins/`.
- **`there are no skills in its skills folder`**: each skill needs its own folder with a
  `SKILL.md`, like `skills/say-hello/SKILL.md`.
- **`its connector … isn't an executable file`**: check the path, then run `chmod +x` on
  the file.
- **`… is a link`** or **`… is a link or special file`**: replace links with real files.

## A tool fails

- **`… isn't set up`**, **`… refused the key`**: the key is missing or wrong. For web search, see
  [search](search.md#not-working). Keys go in `~/.ezharness/.env` and no other `.env`, and need a restart.
- **`plugin tools only run inside bubblewrap`**: install bubblewrap
  (`sudo apt install bubblewrap`). If you set the sandbox to `landlock` or `off`, set it
  back to `auto`.
- **It works by hand, but not for the agent**: it can't see your home folder, your
  environment, or (unless its `access` says so) the workspace and the network. Programs
  installed in your home folder, such as Python packages, aren't there either:
  [what it can reach](plugins-runbook.md#tools-from-a-plugin).
- **`timed out after …`**: raise its `timeout` in `plugin.json`, then `add` it again.
- **`bwrap: execvp …: No such file or directory`**: the program named in the script's
  first line (`#!…`) isn't installed in a system folder.

## An MCP server fails

- **`it needs docker`** (or Bun, or others): ezharness can't run it. If you trust it, run it
  yourself, then add its address: `ezharness plugins mcp NAME http://localhost:PORT/mcp`.
- **`npm isn't installed`**, **`uv isn't installed`**: the server is a package for Node.js or Python.
  Install [Node.js](https://nodejs.org) or [uv](https://docs.astral.sh/uv/).
- **`couldn't download …`**: the rest of the message is from npm or uv. With Python packages,
  only those that don't need building work.
- **`it needs the setting …`**: put the line it names in `~/.ezharness/.env`, then restart
  ezharness.
- **`it refused the login`**: its token is missing, wrong or expired
  ([logins](plugins-runbook.md#logins)). Servers that need signing in with a browser don't work yet.
- **`it stopped: …`**: the rest is its own error message. Often it can't reach something:
  add it again [with more access](plugins-runbook.md#what-a-server-can-reach). It starts again
  the next time your agent uses it.
- **`no answer in … s`**: it's busy or stuck. Starting takes up to a minute, a call up to five.
- **`--allow is for …`**: only hooks of other agents' plugins, and servers that run on your computer
  and come from those or from `plugins mcp`, take it.

## A hook gets in the way

- **`the plugin … stopped this: …`**: one of its hooks said no, for the reason that follows. If
  you don't want that, turn the plugin off: `ezharness plugins disable NAME`.
- **`it has to check this, but its hook didn't work`**: the hook is `required`, and failed. The
  reason follows; a tool stays blocked until it works or the plugin is off.
- **`the plugin … has a hook for … that didn't work`**: it failed, and ezharness carried on.
  `plugin tools only run inside bubblewrap` means bubblewrap is missing. Often it can't reach
  something: add the plugin again [with more access](plugins-runbook.md#hooks-of-other-agents).
- **`plugins made the agent continue 5 times already`**: a hook kept sending your agent back to
  work. Send a message to go on.
- **Every step is slow**: your agent waits for hooks. `ezharness plugins list` shows what's on.

## The gateway won't start with a plugin's connector

- **`no enabled plugin "…" with a connector`**: check the name after `plugin:`. Then check
  that `ezharness plugins list` shows it as `on`, and that its `plugin.json` has a
  `connector`.
- **`the connector of plugin … only runs inside bubblewrap`**: install bubblewrap
  (`sudo apt install bubblewrap`). If you set the sandbox to `landlock` or `off`, set it
  back to `auto`.
- **`the connector stopped; restarting it in …`**, over and over: the program fails. Its
  error messages are in the gateway's log, just above. It can't see your home folder or
  your environment, so a program that works by hand can still fail here:
  [what it can reach](plugins-runbook.md#connectors-from-a-plugin).

## `plugins.json is damaged`

```sh
rm ~/.ezharness/plugins.json
```

Then enable your plugins again.
