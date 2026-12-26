# Add a plugin

Pick the kind of plugin you want below. Review what it can reach before you approve it.

A plugin is a folder that adds any of these:

- **tools**: programs your agent can run
- **MCP servers**: sets of tools that work with most agents, for services and programs of all kinds
- **hooks**: programs that run by themselves, such as a check before each command
- **skills**: how-tos your agent loads when it needs them
- **commands**: messages you send often, under a short name like `/standup`
- a **connector**: another chat network for `ezharness gateway`
- a **voice app**: for [voice notes, or spoken answers](voice.md#use-another-app)
- a **memory**: [another memory](plugins-runbook.md#memory-from-a-plugin) next to ezharness's own, which gets your conversations

It does nothing until you enable it, and it turns itself off if its files change.

Follow this page from top to bottom. To try it out, use the example plugin in step 1.

How plugins behave, and everything `plugin.json` can hold:
[plugins runbook](plugins-runbook.md).
Not working? [Troubleshooting](plugins-troubleshooting.md).

## 1. Get a plugin

ezharness [comes with some](plugins-runbook.md#plugins-that-come-with-ezharness), for documents, news,
the weather, [web search](search.md) and [voice](voice.md). To use one, go to step 3 and give its name,
such as `ezharness plugins add documents`.

**Your agent can make you one:** add `plugin-maker`, restart ezharness, and tell your agent what
you want. It writes the plugin, and you turn it on.

There are many more to choose from. ezharness takes:

- **skills** in the `SKILL.md` format, alone or a repository of them
- **Claude Code, Codex and Cursor plugins**: their skills, commands and MCP servers, and Claude Code's hooks
- **MCP servers** on their own
- **Claude Code marketplaces**: pick a plugin by name

If it's in a public Git repository, there is nothing to download: go to step 2. Otherwise
copy or download its folder to anywhere, or make one:

```sh
ezharness plugins new hello
```

That makes a folder `hello` with one tool, which greets someone. It needs Python 3. Try
the tool by hand:

```sh
echo '{"name": "Ada"}' | hello/hello.py
```

The folder's name and the `name` in `plugin.json` must be the same.

## 2. Read what's in it

Your agent runs a plugin's tools and reads what they print, skills and commands become
instructions to it, and a connector carries your chats and approvals. So read a plugin's files before you
enable it, or only use plugins from someone you trust.

## 3. Add it

```sh
ezharness plugins add hello
```

It shows what the plugin adds, what its tools can reach, and how much longer it makes
each request to the model. Then it asks `Enable it? [y/N]`. Type **y**.

For a plugin in a Git repository, give its address instead of a folder. After a `#` you can
name a tag, a branch or a full commit; without it, you get the newest version:

```sh
ezharness plugins add https://github.com/OWNER/REPOSITORY#v1.0
```

Before it asks, it shows the commit, and where it put the files so you can read them.

To add one skill, copy the address of its folder. For example, this adds the web app testing skill.

```sh
ezharness plugins add https://github.com/anthropics/skills/tree/main/skills/webapp-testing
```

To add a whole collection, pass the repository address.

```sh
ezharness plugins add https://github.com/obra/superpowers
```

To pick a plugin from a marketplace, pass the marketplace address and the plugin name.

```sh
ezharness plugins add https://github.com/anthropics/claude-plugins-official frontend-design
```

**Hooks run on their own**, without asking you. If a plugin has some, the screen shows what they
run and warns you: [the risk of hooks](plugins-runbook.md#the-risk-of-hooks).

For an MCP server, give it a name, and its address or the command that starts it:

```sh
ezharness plugins mcp time uvx mcp-server-time
ezharness plugins mcp files --allow write npx -y @modelcontextprotocol/server-filesystem .
ezharness plugins mcp deepwiki https://mcp.deepwiki.com/mcp
```

**An MCP server can be malicious**, and then it can trick your agent into working against you.
Read the warning it shows, and only connect to a server if you trust the people who make it.

A server that runs on your computer gets the internet and none of your files, unless you say
otherwise with `--allow`: [what a server can reach](plugins-runbook.md#what-a-server-can-reach).
If it needs a login, the screen says what to put in `~/.ezharness/.env`.

## 4. Restart, if it adds skills or a connector, or needs a login

Tools, MCP servers, hooks and commands work from your next message, even in a chat that's open. Skills and
connectors load when ezharness starts, and so does `~/.ezharness/.env`. For those, close and reopen it, or restart the gateway:

```sh
systemctl --user restart ezharness-gateway
```

## 5. Check that it's on

Ask your agent: *use the hello tool to greet Ada*. In the terminal UI, `/status` lists the
plugin next to **plugins**, `/skills` shows its skills with the scope `plugin`, and `/help`
(`!help` in chat) lists its commands.

## 6. Only for a connector: chat through it

Skip this step if the plugin has no connector.

A gateway uses one connector. To use the plugin's instead of Matrix, add these to
`~/.ezharness/config.toml` (or add the lines to its `[gateway]` section if you have one):

```toml
[gateway]
connector = "plugin:NAME"
allow = ["your ID on that network"]
```

If `EZHARNESS_GATEWAY_ALLOW` or `EZHARNESS_GATEWAY_CONNECTOR` is set in
`~/.ezharness/.env`, change it there instead: `.env` wins over `config.toml`.

Follow the plugin's own instructions for logging in, then restart the gateway. Its log
should show `connected to … as …`.

## Later

- **Manage them all:** type `/plugins` in ezharness in the terminal. A green circle is on, a hollow one is
  off. Your chat bot uses the same plugins, so what you change counts there too.

  | Key | What it does |
  |---|---|
  | `enter` | turns it off at once, or shows what it can reach and asks before it goes on |
  | `a` | adds one: paste its GitHub address, or type a folder. You can also type `/plugins add ADDRESS` |
  | `u` | gets the newest version, shows which files changed, and asks. Yes also turns it on |
  | `r` | asks, then turns it off and deletes its folder |

  A **yellow circle** means there's a newer version, and shows yours and the new one. ezharness looks for
  one each time you type `/plugins`, and only for plugins you added from a Git repository with this
  version or later. Files you changed yourself are never overwritten. For MCP servers you added with
  `plugins mcp`, it doesn't look.
- **Just see them:** `ezharness plugins list`
- **Update one:** press `u` in `/plugins`, or `ezharness plugins update hello`. If it isn't from a Git
  repository, change its files, then do steps 2 to 4 again: `add` tells you which files changed.
- **Turn one off:** `ezharness plugins disable hello`. Its tools are off from your next
  message; restart to turn off skills or a connector.
- **Remove one:** press `r` in `/plugins`. Or turn it off, then delete its folder.

**Not working?** [Plugin troubleshooting](plugins-troubleshooting.md) · **How it works:** [plugins runbook](plugins-runbook.md)
