# Changelog

What changed in each release. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and versions follow [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [1.2.0] - 2026-12-31

Your agent can check the Linux computer it runs on, and restart a service or container when you say yes. Other programs
and agents, like Claude Code, can send you files and give your bot tasks. `sudo` and
commands that change services or containers now wait for you, also in auto mode: [what changes for
you](docs/upgrading.md#from-11-to-12-admin-commands-wait-for-you).

### Added

- **Check your Linux server.** Ask for a health report: memory, disks, services, containers, recent errors and a local web
  address. It needs no approval, as it changes nothing. [How to](docs/auto-mode.md#check-your-linux-server)
- **Restart a service or container.** Your agent can start, stop or restart one after you approve it, once or for the
  session. It asks every time if that could lock you out, like SSH, Docker, networking or Traefik, or if it uses files that
  your agent can change.
- What looks like a password or key is left out of the logs that your agent reads. The report says how many possible
  errors it left out, and gives you the command to read the whole log yourself.
- **Files and tasks from other programs.** `ezharness send app.apk "The new build"` posts a file in your private chat, and
  `ezharness tell "Test it"` gives your bot a task. With `--wait`, the answer is printed too. Your bot knows that you
  didn't write it, so it can't approve anything. [Let other agents use it](docs/other-agents.md)
- [Two ready checks for host jobs](docs/messaging-runbook.md#get-an-alert-when-a-check-fails) that write to you only when
  something is wrong: free disk space, and a local web service.

### Changed

- **Admin commands wait for you.** `sudo`, `systemctl restart`, `docker compose up`, `docker run`, `podman` and the like ask
  you each time, also in auto mode, where the safety check used to answer. The same goes for a script that names them,
  after the check has read it. Commands that only look, like `docker ps`, work as before. `ezharness -p` needs `--yes`
  for them, and plan mode refuses them.
- A prompt on the command line that starts with the word `send` or `tell` now needs `--` before it, or quotes around all
  of it: `ezharness -- tell me a joke`.
- `!status` and `!new` show at how many tokens the chat gets summarized, with the room for replies taken into account.

### Fixed

- `ezharness --help` printed `no command`, instead of the help.

## [1.1.0] - 2026-12-29

Your own scripts can run on a schedule, and backups are smaller. If you use the nightly backup,
[set it up again](docs/upgrading.md#from-10-to-11-smaller-backups): it no longer has the files in your workspace.
Going back to 1.0 later? [Cancel your host jobs first](docs/upgrading.md#go-back-to-10).

### Added

- **Host jobs.** Run a script of yours on a schedule, on the computer that the bot runs on: send
  `!jobs host every 30m /usr/bin/python3 /home/you/check.py` in your encrypted chat. You hear about it when it prints
  something or fails. It runs outside the sandbox, and only you can add or cancel one. Linux only.
  [How it works](docs/messaging-runbook.md#host-jobs)
- `!jobs run 1` runs a scheduled job now, so you can see that it works. `!jobs pause 1` and `!jobs resume 1` stop it
  for a while.
- **Jobs and reminders in a room of their own.** Send `!jobs move 1` in the encrypted room where you want the replies,
  or `!jobs move all`. From any room that's yours, you see and manage all your jobs.
  [How to](docs/messaging-runbook.md#get-replies-in-another-room)
- `ezharness jobs` and `ezharness sessions` list your bot's jobs and your past sessions. In the browser, send `/jobs` or
  `/cost`.
- A typo like `/jbos` or `ezharness doctr` gets a "Did you mean", instead of going to the model.

### Changed

- **Smaller backups.** The nightly backup has your chats, memory, settings, plugins and skills, and packs the memory.
  It no longer has the files in your workspace, the agent's scratch files, the browser's logins or the phone's
  connection. To get it, [set the backup up again](docs/upgrading.md#from-10-to-11-smaller-backups).
- Scheduled times are in your computer's own time zone. The line after each reply leaves out cache and reasoning
  counts that your model's server didn't report. `ezharness memory --help` explains each command.

### Fixed

- In chat, a task with something left on its list could send you the same report two or three times in one message. You
  get only the last one, and if the task breaks off before that, the one it already had.
- In the browser on a phone, the **Send** button was partly off the screen.
- In the browser, error messages disappeared after a second.
- Messages about a step that failed were cut off in the middle of a word.
- `ezharness --help` didn't line up, and `--listen` was missing.
- In a long task, your agent couldn't look at any more pictures after the first 8. Now older ones make room.
- A plugin that has a file with a name ending in `.lock` was off after you restored a backup.

## [1.0.0] - 2026-12-27

The first stable release. ezharness is an AI assistant that works on your own computer: give it a folder and a task,
and it reads and writes files, runs commands and reads web pages until it's done. New here? Follow the
[quick start](README.md#quick-start). It takes about 10 minutes.

New since 0.6: your agent can use your Android phone, and a web browser of its own.

### Added

- **Your Android phone.** Your agent opens apps, reads the screen, taps, types and scrolls. It takes the new `phone`
  plugin and the ezharness app for Android 11 or newer. The phone asks you before the agent uses an app, and before it
  presses things like Send, Pay or Install. [Set it up](docs/phone.md)
  - In games and other apps without readable text, it looks at the screen, and taps and swipes by what it
    sees. [Games](docs/phone.md#games-and-apps-it-cant-read)
  - The app can follow full access: then it doesn't ask while full access is on. It's off until you turn it on there.
- **A web browser of its own.** With the new `browser` plugin, your agent opens pages, reads, looks, clicks, types and
  scrolls. It can't reach your own network, download or upload. [Set it up](docs/web-browser.md)
  - On its live page you watch that browser, stop it, or take over and sign in to a site yourself. Your agent can't
    see the browser while you have it, and never gets your password. [Open it](docs/live-browser.md)
- **A name of your choice.** `/soul name Nova` renames your agent. [Make it yours](README.md#make-it-yours)
- **A download for Windows.** The release has a zip with the built programs for Intel and AMD PCs, so you don't need Rust or
  Git to install. [Use ezharness on Windows](docs/windows.md)
- `/yolo` turns on full access in one step, like `/permissions full yes`. In chat it's `!yolo`.
- An MCP server of a plugin can ask for `web` access: public sites, but not your own computer or network.
- Your agent sees pictures that MCP tools answer with.

### Changed

- The [quick start](README.md#quick-start) is for people who are new to this: where to get an AI model and its key,
  what to type, and what to do when it doesn't work. Installing with `./install --download` needs no Rust, and
  `scripts/check.sh` now says so.
- When no model is set, ezharness names the file to put it in. `ezharness doctor` says whether the sandbox is missing
  or held back.
- `ezharness -p` says so when it waits for piped input that doesn't come, as when a script starts it.
- Each new message reuses the model provider's cache of the turn before it. What memory
  recalled and the skills that fit now stay with the message they came for; before, they
  were dropped, and the whole last turn was sent to the cache again at the higher price.
- Working alone in auto mode, the agent tries code it changed before it says it's done,
  when the project has no `Check:` line and nothing ran after the last edit. It's asked
  once per message, and a note shows when it is.
- Your agent looks for pages with its web search first, when it has one.
- The list of an MCP server's tools also says what each one takes, so your agent guesses less.
- When its notes are full, your agent is told to ask you before it removes one that isn't plainly wrong.

### Fixed

- An agent renamed in the title of `SOUL.md` also calls itself by that name. It kept saying Ez. And a title such as
  “Personality” is no longer taken for its name.
- A chat no longer gets stuck when a command prints a NUL character, such as a program's
  serial log. The model provider refused every request after that, `!retry` included. NUL
  is now replaced before anything is sent.
- When the model provider refuses a request, the error now also suggests `!new`, since
  `!retry` usually fails the same way.
- A long task no longer ends when a provider refuses one request that it would take a moment
  later. If the model already answered in that turn, ezharness tries twice more.
- The nightly backup no longer leaves an empty folder in `~/.ezharness/projects/` each time.
- On Windows, `ezharness gateway` finds `ezharness-matrix.exe` next to it. Doctor finds it too, and `ffmpeg` and the others.
- On Windows, `ezharness-matrix login` says why a login failed. It said that it couldn't remove a folder.
- ezharness starts when your home folder is behind a link, as on systems where `/home` leads to `/var/home`. It said
  `unable to open database file`.
- Backups leave out build output in the agent's scratchpads again, such as `target/` and
  `node_modules/`. Run `./backup setup FOLDER` again, with the folder you use, to get the new script.

### Security

- In auto mode, an agent that a web page had fooled could write that you had allowed something, and the safety check
  could take your short "yes" to it as permission. Now a short answer only allows what the agent asked you. To delete
  a whole project on GitHub, your own message has to name it.
- The Matrix connector uses matrix-sdk 0.20.1. The version before had security holes that a dishonest Matrix server could
  use while you verify each other with emojis.

## [0.6.0] - 2026-12-22

### Added

- `!retry` in chat tries your last message again, after an error or for a better answer.
  Words after it are added to the message: `!retry keep it short`.

- `!model` in chat lists the combos you can switch to on ezllm, and warns about a name that
  ezllm didn't list.

### Changed

- `!cost` in chat is made for a phone: the price first, then tokens and how much came from
  the cache. `/cost` in the terminal still has every count.
- `!status`, `!help`, `!todo`, `!sessions` and `!jobs` are easier to read on a phone: what
  matters first, in groups, with a bar for how full the context is.

### Fixed

- On ezllm, a conversation's cost includes its safety checks.

## [0.5.0] - 2026-12-22

### Added

- On an ezllm gateway, ezharness uses the model's context window and effort levels from
  ezllm, names itself and the conversation on each request, and shows ezllm's call id in
  errors. Each turn ends with its cost, `/cost` shows the conversation's, and the agent
  wraps up before the API key's spending cap stops it halfway. `/status` and `!status`
  name the gateway.
- `/status` and `!status` show the effort requests carry when it isn't the one you set,
  such as `medium (sends low)`.

### Changed

- A mid-task correction gives the agent a fresh start after failed calls. Repeating
  unchanged reads prompts it to try another approach.
- Long tasks keep the ends of requests and recent tool attempts when the model
  cannot summarize them.
- Memory searches show more relevant passages and follow corrections within the
  requested dates, with citations for earlier decisions.
- An empty reply from the model, or a tool call it writes out as text, no longer
  ends the turn. The agent is asked to go on, up to twice a turn, and the log says
  why the model stopped.

### Fixed

- A command that never stops printing, like a busy server, stops at its time limit and
  when you cancel it. Before, it ran on, and took more and more memory.
- Ask and plan mode no longer run some commands that write files, or run a program from
  the workspace, as if they only read. Examples are `sort -oFILE`, `git diff --output`,
  `find . 2>&1 -delete` and `./ls`.
- Risky commands are noticed in loops and conditions, in `$(…)` and `bash -c`, and after a
  comment or a pasted text with an apostrophe in it.
- `command -v docker` no longer asks to run outside the sandbox.
- A long command can make thousands of connections without ezharness running out of open files.
- A chat and a scheduled job that save the same notes at once no longer mix them up.
- Live command output shows accented letters and emoji whole.
- `edit_file` no longer damages the special letters in a file that isn't UTF-8: it says so
  instead. Rewriting a file with Windows line ends keeps them.
- `grep` searches a file you name however big it is (up to 256 MB), and says which big files
  it left out of a folder. In a very long line, it shows the part that matches.
- Notes that can't be read, or that two chats change at once, are never overwritten.
- Reading a named pipe no longer hangs the agent.
- `web_fetch` keeps the text after a `<` that isn't a tag, as in `a < b`.
- A reminder set with `in_minutes` or `research` as text works.
- A bug in one tool no longer leaves a chat busy until a restart: the agent is told, and
  goes on.
- A reply that is cut off at the model's output limit is asked for again, instead of
  counting as the answer. A tool call that broke off halfway is asked for again too.
- Servers that refuse extra fields with HTTP 422, and Claude models that take no effort
  level, work.
- When the model is busy while it summarizes a long task, ezharness tries again before it
  settles for a simpler summary.
- Requests that the model refuses don't count against the turn's token budget.
- In chat, photos with the same name that you send together are all kept, and a file with
  a very long name arrives. If a file can't be taken, you're told.
- A ✅ on an approval counts only for that one, and a long command says how much of it
  isn't shown, with its start and end.
- A connector or a voice app that hangs no longer blocks the gateway.
- Voice apps that stay loaded, like faster-whisper and Kokoro, do stay loaded. They stopped
  after each use, and then every second voice note or spoken answer failed.
- `ezharness-matrix` stops if its list of trusted identities is damaged. Before, it
  trusted whoever wrote first.
- Learning from conversations waits when the model's key expired or has no credit, instead
  of giving up on those conversations.
- Hosted MCP servers that restarted work again without restarting ezharness.
- The browser no longer loses what the agent said before when a reply is retried, and a long
  conversation takes far less work while a task runs.
- In the terminal, a resumed task that was cut off says so, a message that can't be sent goes
  back to the input, and a flood of output from `!command` no longer freezes the screen.
- An approval in the terminal shows the end of a long command, and how many lines it leaves
  out. Characters that would hide text show as symbols.
- A new `~/.ezharness` folder is readable by you only.
- A repeating reminder that couldn't be sent for a week goes on at its next time. It never
  came again.
- `ezharness-matrix login` keeps the login you had until the new one works. A mistyped
  password used to delete its encryption keys.
- `AGENTS.md` and `CLAUDE.md` can't bring in a file from outside the project, or a secret
  one, through a link. If one is a link to the other, it's sent once.
- Text piped into `ezharness -p` is no longer dropped when it isn't UTF-8 or is over 2 MB.
- A comment after a value in `.env` isn't part of the value: `EZHARNESS_MODEL=NAME # note`.
  Put quotes around a value that has a space and then `#` in it.
- `--full-access=false` is refused. It turned full access on.
- On Windows, `folders` in `config.toml` takes paths like `C:\\work`.

## [0.4.0] - 2026-12-18

### Added

- Releases are published with built programs for Linux on x86-64 and ARM64.
  `./install --download` installs the latest one without building it, and checks it against
  the release's checksums. An unpacked release installs itself with `./install`.

- `/status` and `!status` show the permissions in force: sandboxed or full access, and what
  you approved for the session or until the task is done.
  They also show the session's tokens, with how much of the input the provider's prompt
  cache served, and what summarizing and delegates used. `/cost` shows the cache share too.
- `edit_file` finds text whose lines are all indented a few spaces more or less than in the
  file, if it is in one place only, and keeps the file's indentation.
- A voice-note app can stay loaded between voice notes, like a speaker can:
  `"transcriber": {"run": "transcribe.py", "warm": true}`. The faster-whisper plugin
  now works this way. Get the new version with `ezharness plugins add faster-whisper`.
  A voice app left unused for 15 minutes stops, giving back its memory (about 700 MB for
  faster-whisper's small model), and starts again for the next note or answer.
- Serve the browser interface behind an HTTPS reverse proxy with
  `ezharness web --public-origin https://ezharness.example.com`.
- Connect from a fresh browser tab by pasting a private link or access key.
  The connection screen also tells you how to recover when a key is rejected.
- Set `EZHARNESS_WEB_ACCESS_KEY` in your profile to keep the browser access key
  across server restarts.
- Doctor and the browser show the installer-managed release ID.
- The browser keeps drafts during an outage and shows how to reopen the session
  after a server restart.

- In chat, the progress card shows that a long task is alive. Its top line says how long ago
  the agent last did something, a slow action shows how long it has run, and the card is
  updated at least once a minute. When you write during a task, the card moves below your
  message. `!status` says what the agent is doing now, and always shows the effort.
- In chat, the progress card shows what the agent says in full, with its line breaks, instead
  of cutting it at 180 characters. A card left behind when you write keeps its last words.
- `!status` in chat shows how full the context is during a task, not only between tasks,
  and the share of it at which older turns get summarized.
- In the browser, status lines such as "Waiting for approval" and the connect screen's errors
  are readable: they used a grey too faint to read. Screen readers announce the agent's replies,
  questions and approval requests. A request takes focus, and the tab's title says it waits.
- In chat, `!status` says whether full access is on. `!permissions full` says that full access
  is still off until you confirm.
- The terminal app follows [`NO_COLOR`](docs/environment.md#terminal): set, it uses your
  terminal's own colors.
- On a chat task longer than 10 minutes, each item the agent checks off its list also comes
  as a message, with what's next, so your phone tells you how it's going.
- Scheduled jobs run at their time, alongside a chat task, instead of waiting for it. A chat
  message no longer stops a running job.
- Anthropic's Messages API works directly with [`EZHARNESS_PROVIDER=anthropic`](docs/environment.md#model),
  with streaming, tool calls, prompt caching and effort. Replies get 64,000 tokens, so
  thinking doesn't cut a long file short.
- `ezharness web` opens an optional [browser interface](docs/browser.md) on your own computer.
  You can chat, approve actions, go back to saved sessions, and look at tool output and
  numbered diffs. Replies show as Markdown, a conversation saves as a Markdown file, and
  keyboard shortcuts reach the sessions, the outputs and the message box. It has an
  **Effort** menu, and `--listen 0.0.0.0:8765` lets you use it from another device.
- Full access: `/permissions full` in the terminal, `--full-access` with `-p`, the **Access**
  menu in the browser, or `!permissions full` in your private chat. It turns off the sandbox,
  approvals, the safety check and the workspace limits, after a warning. A restart turns it
  off. It never applies in plan mode or with someone else in the chat.
  [Full access](README.md#give-the-agent-full-access)
- ezharness runs on Windows. Commands run in PowerShell, or in Git Bash without it. Windows
  has no sandbox, so in PowerShell every command asks or goes to the safety check, and
  plugins run with all your rights, after a warning. `install.cmd` builds and installs it,
  and `install.cmd rollback` goes back. [Use ezharness on Windows](docs/windows.md)
- `ezharness doctor --check-model` sends the model one small request, to check it answers.
- `scripts/check.sh` checks what ezharness needs before you install, and says how to get
  what's missing. `./install` runs it first.
- Auto mode works by itself: a safety check answers in your place, in the terminal, in `-p`
  and in your private chat. It reads scripts before it lets them run.
- Plan mode ends with a choice: start in auto mode, start in ask mode, or keep planning.
- Commands ask before they reach a new site. You can pick more folders for the sandbox.
- Nightly encrypted backups, and a way to get everything back ([recovery](docs/recovery.md)).
- Memory finds what you said by meaning too, with optional local search models. It finds
  conversations by date ("last week"), earlier replies of the agent, and whole sessions.
- Conversations from another agent can be imported, with their dates.
- Memory plugins: Mem0 or Hindsight can remember next to ezharness.
- The agent searches its skills, and the skills that fit come with each message.
- After long work, the agent asks itself, unseen, whether a skill should keep what it learned.
- The gateway log has each turn's warnings, compactions and look-back results.
- `bench/hard.py`: harder tasks with shell, to compare ezharness with Claude Code on the same model.

### Changed

- Memory search runs its models inside ezharness. `setup.py` now also downloads ONNX
  Runtime 1.23.2 next to the models, and search no longer needs a Python environment. Run
  `python3 -B src/native_memory/setup.py ~/.ezharness --encoders-only` once to get it; until
  then the Python worker is used, as before. Stored vectors stay valid. The local learning
  model still runs in Python.
- The browser animates with its own `element.animate`. The 64 KB Motion bundle is gone,
  and building the stylesheet no longer needs `motion` or `esbuild`.
- The agent's search of earlier conversations ranks like automatic recall: a message that
  decides something comes before one that asks, the same words twice count once, a name
  like `pre-commit` or `src/llm.rs` as written comes first, a message that was replaced
  names the newer one, and what was learned from the user's words is listed with it.
- Recall reads both ends of a long pasted log or trace, so the question after it counts.
  "since 2026-03-03" and "after March 3, 2026" limit it to what came later.
- Learning shows the model the latest decisions and preferences, so a change in other
  words ("everything is on pnpm now") still replaces what it changes. An answer to a plan
  or a question of the agent's can be learned as a decision.
- A bare "ok", "yes" or "continue" no longer triggers automatic recall or skill hints.
  Recall and the skill hints are found at the same time.
- The look back after a long turn only runs when the turn changed something or ran a
  command.
- With Anthropic, the system prompt and tools keep a cache mark of their own, so a
  new session in the same folder reads them from the cache.
- The browser prints the launcher path on its own line and shows when a task is
  waiting for approval or an answer. The terminal, browser, and Matrix explain
  how to continue after stopping a task.

- Each workspace has a folder in `~/.ezharness/projects/`, named after its path, and the
  workspace keeps only your files. Its notes, skills, conversations, scratchpad, jobs and
  reminders move there by themselves when ezharness starts ([upgrading](docs/upgrading.md)).
- The modes are auto, ask and plan, everywhere. Auto is the default. `unattended` is read as auto.
- Look-back waits for 20 tool calls instead of 8.
- The agent doesn't save branches, versions or what's deployed as notes: it checks them.
- Kokoro stays loaded, so spoken replies start sooner.
- Each request is smaller: the rules for working alone are shorter, and `-p` no longer offers the tools that wait for an answer.
- Reads that run together no longer wait in groups of four: a slow page doesn't hold up the
  files after it.
- Memory's search by meaning takes a third less time.
- `grep` takes about half the time when most files don't match.
- The safety check, learning and each new task use the connection to the model that is
  already open, when there is one, instead of making a new one each time.
- A plugin's output shows in batches, like a command's.
- Memory and skills lookups, sub-agents that search earlier conversations, and plugin tools
  that don't change files run at the same time as other reads, when nothing has to ask you.
- When a call fails the same way twice with nothing working in between, the agent is told
  to work out why before it tries again. Working by itself, it stops after 8 rounds in which
  nothing worked, and says what it tried.

### Fixed

- If the ONNX Runtime library in the model folder won't load, memory search uses the Python
  worker, or words alone, instead of failing every search. `ezharness memory doctor` says why
  and how to fix it.
- A skill, memory note or file is never written as one of the notes ezharness leaves in a long
  conversation in place of text it dropped, such as `[Older completed write payload omitted…]`.
  On 2026-12-16 a look back saved a skill that way, and the skill lost its 116 lines.
- Saving a skill without a scope changes it where it is. It used to start a project copy that hid
  the global skill. A save that would cut an existing skill of 15 or more lines by half is refused,
  and a save that changes nothing says "unchanged", not "improved".
- The look back runs only in auto mode. In ask mode it changed skills without asking.
- A file read one page at a time can be overwritten only after every page was read.
- The context meter no longer shows the size of the unseen look back after a long turn.
- A long task compacted twice keeps one progress note, with what both compactions
  learned, instead of stacking a new note on the message each time.
- Doctor reports a missing model as a setup error. The quick start checks the provider
  connection before the first task.

- In print mode, an unknown `--resume` ID reports an error. With `--resume=ID`, a prompt
  that matches the ID is kept.
- Doctor's columns line up when a check is `optional` or has a long name.
- The agent was told that long shell output is saved in a folder that nothing wrote to. It's
  told where the output really is.
- A request field that one model refused is no longer dropped for every model: after
  `/model`, the new one gets its effort level and token limit again.
- What memory and skills add to your message stays in one place for the whole task, so the
  provider's prompt cache keeps working after the agent opens a picture.
- An error that has nothing to do with pictures no longer makes the agent drop them.
- A file that changes while you decide on an edit isn't written over: the agent is told to
  read it again.
- A long session keeps saving long tool output: the oldest of its 32 saved outputs goes,
  instead of the newest being lost.
- Updating a skill without a description keeps the one it had.
- A correction made with `ezharness memory correct` can be found by search and read on its
  conversation's page, like what you said.
- A project whose name contains another's, like `my-app-docs` and `my-app`, is told apart
  when you name it.
- Conversations imported from an older version get search by meaning too, and
  `ezharness memory reindex` keeps them.
- When a long message of yours matches by one sentence, memory shows that sentence.
- Several memory searches at once no longer fail with "local memory worker is busy".
- A turn that ends while memory is still indexing the one before is indexed too.

### Security

- Commands no longer share your package caches, so code planted there can't run at your next build.
- A workspace's `.env` can't set the model's address or key.
- ezharness's own git commands run with no network.
- Commands can't reach the name resolver's socket, and `/var/log` is hidden.
- File tools refuse every file in a folder named `secrets`.
- Under Landlock, commands can't read saved conversations any more: only the scratchpad and
  skills of the workspace's folder are open to them.
- Only your own chats can save or delete skills, and plan mode can't change them. Skills
  come up in all your chats, so another chat could have left instructions in one.
- `outline` refuses secret files like `read_file` does, and doesn't count as reading a file
  before it's overwritten.

## [0.3.0] - 2026-12-11

### Added

- Memory: conversations are saved and come up by themselves, in the terminal and in your
  private chat, with where they came from. Look them up, correct them or forget them.
- `ezharness doctor` checks your setup, and only looks.
- Reminders in plain words, and scheduled daily research with its history and next run.
- Progress cards on the phone recover after a stop or a restart.
- Voice notes are understood, and answered aloud, with apps on your own computer.
- Built-in plugins: documents, feeds and weather. Web search with Tavily or Firecrawl.
- Plugin tools, MCP servers, hooks and your own commands. `/plugins` in the terminal.
- The agent sees pictures, reads several files at once, and stops right away.
- Interrupted tasks pick up where they stopped. The project's own check runs when the agent says it's done.
- `./install` installs both programs as one release, with `./install rollback`.
- Commands can get packages with uv and Bun.
- The MIT license.

## [0.2.0] - 2026-12-10

### Added

- The terminal app, print mode (`-p`) and the encrypted Matrix gateway.
