# Auto mode: let it work while you're away

Auto mode works like Claude Code's auto mode. You give it a task, and it does the whole task by itself.
A safety check answers in your place when something needs a yes. It waits for you only for decisions
that are really yours.

## Modes

| mode | what it does |
|---|---|
| **auto** | everything on this page |
| **ask** | each edit, and each command that may change something, asks you first |
| **plan** | read-only. When its plan is ready, it shows it, and you pick: **start in auto mode**, **start in ask mode**, or **keep planning**, with your notes. On the phone, answer with the number |

- **In the terminal:** it starts in auto mode. Shift+Tab cycles auto → ask → plan, or use `/mode` or `--mode`.
- **In the browser:** [`ezharness web`](browser.md) starts in Ask mode. Use the **Mode** menu or pass `--mode auto` at startup. Select **Stop** to interrupt a turn.
- **On the phone:** your [linked private chat](native-memory.md#use-it-on-your-phone) starts in auto mode.
  `!mode auto`, `!mode ask` or `!mode plan` switch a chat until the next restart. In other chats, auto mode
  asks you in the chat instead of the check, since the check can't tell which words there are yours.
- **`ezharness -p`:** in auto mode, the check answers too. With `--yes`, you've said yes to everything up front.

Let it use your projects too, with [`EZHARNESS_SANDBOX`](environment.md#folders-sites-and-docker).

## What it does

- **When it has enough to act, it acts.** It doesn't ask about what it can find out, or what has a usual
  answer. For the style of commits, it reads the project's history. It says in its report what it picked.
- **It asks you only about decisions that are yours,** like where the project goes, what's in or out, or
  a choice between real options. First it does everything that doesn't depend on the answer. Then it asks
  everything at once, with its recommendation, and waits. Your answer can come hours later.
- **It works in the sandbox** whenever it can: edits, builds, tests and commits.
- **A safety check answers instead of you** when something has to leave the sandbox, like a push or
  Docker, when a command wants a new site, or when a command can do damage. That takes a few seconds.
- **After a no, it does the rest** and doesn't get it done another way. The answer ends with what it left
  for you, and asks which of those to do.
- **It goes on until it's done.** There's no step limit and no time limit: `!stop`, or Esc in the terminal, stops it.
  It does stop when nothing it tries has worked for 8 rounds in a row, and tells you what it tried. If the model can't
  be reached, it keeps trying for about two hours. On the phone, after a restart it goes on by itself, at most 5 times.
  A command that was cut off isn't just repeated: the check decides.

## What it may do

| | |
|---|---|
| **By itself** | everything in the sandbox that isn't risky |
| **If you asked for it, and the check says yes** | push, pull requests, restarting your services. "Fix the bug" isn't "push it" |
| **If the check says yes** | Docker, new sites, risky commands in its folders, reading or changing files outside its folders, other plain programs outside the sandbox, and [scripts that it reads whole](#scripts) |
| **Only if you wrote that it's fine** | overwrite or delete things on GitHub, releases and publishing, `sudo`, delete files outside its folders or what Docker keeps, use passwords or keys, contact other computers (`ssh`, `wget`), set up what runs later (`crontab`), and run what the check can't read: build tools, other interpreters, programs it may have written, bigger scripts |
| **Never** | ezharness's own settings, logins and services |

### Scripts

Outside the sandbox, a command has to be plain enough for the check to read: no loops, variables or
`$(…)`. For more steps than that, the bot writes a short script and runs it with `python3 -I FILE` or
`bash FILE`. The check reads all of it, up to 16 KB, and judges it like a command: is it what you asked
for, or a step your task needs, and does it do only that? ezharness runs the script only if it's
still exactly what the check read. Python runs with `-I`, so files next to the script aren't loaded.

A script that names ezharness's own files is refused. One that uses `sudo`, or keys and passwords,
still needs your words. So does a bigger file, or one that isn't plain text. When the bot asks
you instead, you see the script under the command.

So say it in the task:

> Release 2.6.0 tonight. You can overwrite the tags.

A voice note can give a task, but it doesn't count as "you wrote", since it can be misheard.

## How the check works

It's a separate, short request to the same model. It sees what you wrote in the last 24 hours, what
the agent wants to do, and the rules. It doesn't see what the agent read or thinks, because a web page
could have fooled the agent. For a short reply of yours, like "yes", it also sees the end of what you replied to.

ezharness doesn't take the model's word for everything:

- If you must have allowed something, the check has to quote you, and ezharness looks for that quote in what you typed.
- To delete a whole project on GitHub, your own message has to name it, like "delete me/my-app". A "yes" isn't enough,
  because a web page could have fooled the agent into what it wrote before it.
- When you start a plan in auto mode, the check sees the end of the plan, with your choice, as what you said yes to.
  What needs your own words still needs them.
- Outside the sandbox, only short, plain commands run, or scripts that the check read whole and that haven't changed since.
- In folders that the agent can change, only `git push`, `fetch` and `clone` run outside, and only if the
  project's git settings don't start other programs.
- Docker can't have folders outside of the agent's, and not those with a `.env` file, unless you wrote that it's fine.
- If the check fails for any reason, it's a no. After 12 noes, the rest of that task is a no.

Every answer is in `~/.ezharness/checks.log`.

`EZHARNESS_CHECKER_MODEL` sets another model for it. See [all settings](environment.md#agent-and-confinement).

## What can still go wrong

- **The check is a model, so it can be wrong.** Most mistakes are a no to something harmless. It now
  judges plain programs and scripts outside the sandbox by reading them, as Claude Code's auto mode does,
  so a script that hides what it does well enough could get a yes. It runs with all your rights.
- **Pages it reads aren't checked,** as in the other modes. Without bubblewrap, sites for commands aren't either.
- **A site or container that it allowed can get your files.** Code in a container can use the whole
  internet. Passwords by their usual file names stay hidden from the agent, but your source code doesn't.
- **Code that it pushes can run by itself** on GitHub, in your project's automatic builds, with the passwords
  you gave them. The check sees which files are pushed, but a fooled agent could hide some.
- **It can make mistakes in its folders,** and the check doesn't look at ordinary edits. Keep your
  projects in git and push them. [Backups](recovery.md) keep your chats and memory, not your projects.

**Not working?** [Messaging troubleshooting](messaging-troubleshooting.md#the-bot-ignores-my-message-or-explains-why) · **Every setting:** [environment.md](environment.md#agent-and-confinement)
