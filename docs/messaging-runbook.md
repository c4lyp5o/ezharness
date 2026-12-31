# Use ezharness in Matrix

Use this page while chatting with the bot. Find commands, check a daily digest, or see what happens after a stop or restart.

This page covers how the gateway behaves, who it listens to, and its limits. **To set it
up, follow [Turn on messaging](messaging.md).** If something goes wrong, see
[troubleshooting](messaging-troubleshooting.md).

## What runs

- **`ezharness gateway -C <folder>`** runs the agent in one workspace, with the same path
  jail, sandbox, modes, memory and skills as the terminal. It owns everything about the
  agent: conversations, sessions, approvals, commands and formatting. It logs to stderr
  (in the journal when it runs as a service).
- **`ezharness-matrix serve`** is the Matrix bridge. The gateway starts it as a child
  process, and they talk in one JSON object per line ([protocol](connectors.md)). If it
  crashes, the gateway restarts it after 1, 2, 5, 10, 30, then 60 s.

The agent may commit in repositories inside the workspace. A git hook or config change
there would run unsandboxed the next time *you* run git in that repository. So after each
command, ezharness checks the repositories up to two folders down, and warns (in the chat
too) when one's hooks or config changed.

Since the bridge faces the internet, it runs in its own bubblewrap sandbox:

- It has network access, and it can write only to `~/.ezharness/connectors/matrix/`.
- It can't see your home folder or the workspace.
- It gets none of your environment: no API keys, and not `EZHARNESS_MATRIX_PASSWORD`.

## In the chat

- **While it works:** it shows "typing…" and a [progress card](#the-progress-card) that
  updates itself. Simple questions that need no tools get no card.
- **The answer** arrives as a new message, so your phone notifies you. Long answers are
  split at about 6000 characters, never inside a code block. If the project has a
  [check](../README.md#check-the-agents-work), the answer ends with how it went. Other rooms
  wait while it runs: up to 5 minutes each time.
- **Approvals:** risky commands, and anything in ask or plan mode, come to you as a
  message showing the command or the diff and why it's asking. Reply:
  - **y** to allow
  - **n** to decline
  - **s** to allow the same kind of action until the agent is done with this turn, when that's offered
  - **a** to always allow this kind of action for the session, when that's offered
  - anything else to decline and say what to do instead

  For shell commands, **a** applies to direct calls to the same program by name. When a chain,
  pipe, redirection, variable expansion, command substitution, environment prefix, explicit
  path, or common shell wrapper prompts for approval, use **y** to approve it once. The same goes
  for **s**, which for a risky command also covers only the same risk. New sites, and commands
  outside the sandbox other than Docker's, don't offer it.

  A ❌ reaction also declines. See [reactions](#reactions-and-approvals) for why a ✅
  doesn't approve.
  In your private chat, in auto mode, a [safety check](auto-mode.md) answers instead. Only admin commands
  wait for you, like `sudo` or `docker compose up`: type **y** or **n**.
- **Questions** from the agent arrive with numbered options. Reply with a number, an
  option's text, or your own answer.
- **Messages sent while it's busy** reach it at its next step, like typing in the
  terminal while it works (it reacts 👀). A message in another room waits its turn (⏳):
  the gateway runs one chat turn at a time. Scheduled jobs run alongside it.
- **Files and pictures you send** are saved in the agent's scratchpad, in `scratch/inbox/`
  of the workspace's folder in `~/.ezharness/projects/`, and the agent is told where they are. Each can be up to
  50 MB. The agent [looks at pictures](#pictures).
- **Files from the agent:** ask for one, such as "send me the report", and it arrives in the
  chat. [More](#files-from-the-agent)
- **Sessions:** each room is its own session, kept in [memory](native-memory.md). In a linked
  private chat you can [move between phone and desk](#phone-and-desk). The room → session map is in
  `sessions/chats.json` of the workspace's folder.

## The progress card

One message per task, edited in place. It is a notice, so it doesn't notify.

```
⚡ Working · 0:41
☑️ Find the specs
☑️ Verify pricing
🔸 Save a summary

🌐 1 page earlier

💬 AMD's page for the Max+ PRO 495 checks out. Now verifying pricing…
   🌐 videocardz.com · First AMD Gorgon Halo PC launches · 20k
   🔎 "Ryzen AI Max PRO 490 specs"
   📝 notes/amd-gorgon-halo.md · new · 80 lines
   💻 wc -l notes/*.md ⏳
```

- **The checklist** is the agent's task list: ☑️ done, 🔸 in progress, ⬜ to do.
- **Each step** is what the agent said (💬), in full, with the actions it then took under it.
- **Actions:**
  - 🌐 a page (site and title) and 🔎 a web search (the query)
  - 📖 read, ✏️ edit, 📝 new or rewritten file
  - 🧪 the project's [check](../README.md#check-the-agents-work)
  - 💻 command, 🔍 code search, 📂 listing, 🧭 outline
  - 🧠 memory, 🛠️ skill, 🕰️ recall of earlier sessions
  - 🤖 sub-agent (its actions are marked ↳), ❓ question
  - 🧩 a plugin's tool, such as [web search](search.md), and 🔌 an MCP server
  - 🪝 a plugin's [hook](plugins-runbook.md#hooks-from-a-plugin) told the agent something
- **State:** ⏳ means still running; ❌ means failed, followed by the reason. An action
  that runs for 10 seconds or more shows its time, like `💻 make ⏳ 4:10`.
- **The top line** says how long ago the agent last did anything (`last activity 12 s ago`),
  or that it's waiting for your answer. With nothing new, the card is still updated once a
  minute, so a clock that moves means the task is alive.
- **When you write during a task,** the card moves below your message. The old card says
  ⤵️ Continued below, and keeps what the agent last said.
- **On a task longer than 10 minutes,** each item it checks off its list also comes as a
  message, so your phone notifies you: `☑️ Build the probe` and `🔸 Next: Run it · 1 of 2 done · 11:00`.
  The card then moves below it.
- **Older steps** are counted (`🌐 9 pages · 💻 2 commands earlier`) once the card is full.
  What the agent said last always stays; older actions make room for it.

When the task ends, the card becomes a receipt, and the answer arrives below it:

```
✅ Done · 0:53 · 12 steps
🌐 9 pages · 🔎 2 web searches · 📝 1 file written
📝 notes/amd-gorgon-halo.md · new · 80 lines
```

It ends in ⏹️ Stopped or ⚠️ Failed instead when it didn't finish, and then keeps the last
steps, so you can see where it stopped.

**Every step, in a thread.** With `EZHARNESS_GATEWAY_STEPS=thread`, each finished step
is also posted in a thread under the card, in full, with nothing collapsed. The room stays
tidy, and tapping the card's thread replays the whole run. Thread messages are notices
too, and under a strict rate limit they can lag a little behind the card.

## Pictures

Send a picture and the agent sees it, if your model can. It can open ones in the workspace too.

- **Formats:** PNG, JPEG, WebP and GIF, up to 10 MB each and 8 per message. iPhones often make HEIC
  files, which don't work: send a screenshot or a JPEG instead.
- **Where it goes:** to your model's provider, like your messages. Before that, ezharness takes
  out what the file says about where and how it was taken (except in GIFs, which cameras don't
  make). The copy in your workspace keeps it.
- **How long:** while the agent works on that message, at about 750 to 4,000 tokens per request
  each. If you ask about it later, it opens the file again.
- **If your model can't see:** the progress card says `the model didn't take the picture`, and the
  agent goes on without it. Some models don't say so, and make something up instead.

## Voice notes

Voice notes are off until you [choose an app](voice.md) for them. Then record one in your encrypted
direct chat. It goes into that conversation like a typed message, and the bot answers in text. It
[speaks the answer too](voice.md#hear-the-answers) if you choose an app for that, and `!voice` says
[when](voice.md#when-it-speaks). Type your chat commands and your answers to approvals.

- The gateway processes one voice note at a time while keeping chat responsive. Use
  `!stop` to stop a transcription, or a spoken answer that is on its way.
- Notes are limited to two minutes and 8 MiB. A transcription can take up to 90 seconds.
- The audio goes to the app you chose, sandboxed on your machine with no network or workspace access. The
  gateway removes its temporary audio copy before transcription. The configured chat
  model and saved chat receive the transcript.
- A spoken answer is made the same way, and goes only to an encrypted chat with just you and the bot. If
  someone else has joined by then, it isn't sent.
- Ordinary audio attachments keep their file behavior. With voice transcription off,
  voice recordings use the same attachment path.

## Files from the agent

The agent can send you any file in the workspace: a report, a picture, a zip of a folder.

- **How big:** up to 50 MB each, or less if your homeserver's limit is lower.
- **What it won't send:** anything outside the workspace, secret files such as `.env` (the
  same ones it can't read), and ezharness's own files.
- **Where it goes:** only to the room you asked in, end-to-end encrypted. If someone who isn't on
  the allowlist has joined, it isn't sent.
- **It doesn't ask first,** in any mode: it changes nothing, and only you get it.

Other programs and agents can send you files here too, and give your bot tasks:
[let them reach your bot](other-agents.md).

## Reminders

Ask in your own words, in your encrypted direct chat:

> Remind me to call the dentist tomorrow at 9.\
> Every weekday at 7, remind me to take my vitamins.\
> What reminders do I have? Cancel the dentist.

The bot says whether it's set, and for when. You can go on chatting. When it's time, you get a
message that starts with ⏰.

- **How often:** once, every day, every weekday or every week. Times are those of the computer it
  runs on.
- **If the bot was off,** the reminder comes when it's back, and says that it's late. One that can't
  be delivered for a week is dropped.
- **See or cancel them yourself:** `!reminders`, and `!jobs cancel r1`. In the terminal or the browser, `/jobs`.
- **Get one in another room:** [move it](#get-replies-in-another-room), like `!jobs move r1`.
- **Where it goes:** to the chat you asked in, after the connector checks that only you and the bot
  are there.

You can ask for a daily digest in the same way: "every morning at 7, send me the AI news".

## Scheduled jobs

Send `!jobs add 07:00 +08:00 Find today's AI news and send me the highlights` in your encrypted
direct chat. The time is 24-hour and the offset is fixed. Use `+08:00` for Malaysia. The first run
is at the next scheduled time. The bot answers with ✅ and the first run, or ❌ and what to fix.

- **See or cancel a job.** `!jobs` shows its next scheduled date and time, fixed UTC offset
  and latest outcome. Use `!jobs history 1` for up to seven recorded occurrences, with
  reasons for skips, stops and failures when available. `!jobs run 1` runs it now, and
  its schedule stays the same. `!jobs cancel 1` (or `delete`) removes the
  schedule and its history. On the bot's computer, `ezharness jobs` lists them too. Add
  `history 1`, `pause 1`, `resume 1` or `cancel 1`. In another folder than the bot's, it says which command to use.
  In the terminal app and the browser, it's `/jobs`.
- **Pause a job.** `!jobs pause 1` stops its scheduled runs until you send `!jobs resume 1`. Runs that it missed
  aren't made up for. You can still try it with `!jobs run 1`.
- **What it can use.** Each run starts fresh with Tavily or Firecrawl (search and page reading),
  `feeds` and `weather`, if you approved them. The tools need bubblewrap. Jobs have access to search results and the prompt you entered.
  A run can use up to 150,000 estimated model tokens (`EZHARNESS_JOB_BUDGET_TOKENS`) and five minutes.
  After three minutes, or when the tokens are nearly used up, it stops searching and sends what it has.
  Your search provider may also bill for searches. `feeds` and `weather` are free.
- **When it runs.** At its time, even while the bot works on a chat. A chat doesn't wait for a job, and a job doesn't stop a chat. One job runs at a time.
  If the bot is offline at the scheduled time and still 6 hours later, it skips that occurrence.
  Restarting after a job starts skips the rest of that run. The next daily run stays scheduled.
  On reconnect, the gateway records the latest missed slot it can observe. Several days
  offline can therefore appear as one skip. An unconfirmed running or sending entry
  is shown as interrupted after its 15-minute start window.
- **Where it goes.** A digest goes to the encrypted chat where you added the job, or [moved it to](#get-replies-in-another-room), after the connector checks that
  only you and the bot are joined. A delivery already sent to Matrix can remain after cancellation.

### Get replies in another room

For example, a room that's only for alerts, with its own notification setting.

1. In your Matrix app, create a private room with encryption on.
2. Invite only the bot. It joins by itself. In a room with anyone else, it doesn't post what jobs say.
3. In the new room, send `!jobs`. You see all your jobs, and which ones reply in another room.
4. Send `!jobs move 1`, with the job's number, or `r1` for a reminder. `!jobs move all` moves everything.

You should see **Moved here**. The schedule stays the same, and you don't have to approve a host job again.

This works in rooms where you're verified and linked as the bot's owner, like for host jobs. From any of those you
can also run, pause and cancel all your jobs. In another private room you only see the jobs that you added there.

## Host jobs

A host job runs a script you chose, on the computer that runs the gateway, on a schedule. Send
one of these in your verified encrypted direct chat with the bot, the same chat as `!jobs add`:

- `!jobs host every 30m /usr/bin/python3 /home/me/check.py --quiet` (from `1m` to `24h`, like `90m` or `2h`)
- `!jobs host daily 07:00 +08:00 /bin/sh /home/me/backup-check.sh`

The interpreter and script need absolute paths. The script is a regular file of at most 256 KiB
(its last path part can't be a symbolic link), with up to 16 arguments of 256 bytes. Arguments are
split at spaces; there is no quoting. The agent has no tool for this and can't create or change a
host job. Only you can, by this command. `!jobs` lists them as `host: script name`, and
`!jobs cancel 1` removes one, and `!jobs pause 1` stops it for a while. Send `!jobs run 1` to try it now: then you also hear about it when it
went well and printed nothing.

- **It is not sandboxed.** It runs outside the sandbox with your user's rights and no
  input, and is stopped after 120 seconds. Of the environment it gets only `HOME`, and a `PATH` with the system's
  folders: for a program elsewhere, like in `~/.local/bin`, write its full path in the script. The reply when you approve it says
  so, with the interpreter, script, arguments, schedule and the start of the script's SHA-256.
- **Pinned by digest, the rest is not.** Right before each run, the script's SHA-256 has to be the one you
  approved, or it doesn't run. The interpreter, and files that the script uses, are not pinned. If you edit the script, the run fails with "script
  changed since you approved it". Cancel the job and approve it again. The script runs
  from where it is, so it finds the files next to it, with working directory `/`.
- **Not from the agent's folders.** The interpreter and script can't be where the agent can change files:
  the workspace, folders you added, `~/.ezharness`, and with a sandbox also `/tmp`, `/var/tmp` and `/dev/shm`.
  Links on the way count too, so the Python of a `.venv` in your workspace doesn't work: use `/usr/bin/python3`, or
  a venv somewhere else. This is checked when you approve the job and before each run. Not checked is what the script
  itself uses, so don't let it run or load files from those folders. With full access on, the agent can change
  any file you can.
- **Silent on success.** A run that exits 0 and prints nothing sends no message, and shows as
  `sent` in `!jobs history`. Anything printed, a non-zero exit, a timeout or a changed script
  sends `**Host job #1**`, the exit status and the last 3,000 characters of output, to your
  encrypted chat. When it failed, stderr comes first. Output is untrusted text: control characters are removed and it's never given to a model.
- **Stopped runs.** Restarting the bot, or losing the connection, stops a script that's running. You get no
  message about that: `!jobs history 1` shows `stopped`, and the job runs again at its next time.
- **The job store is trusted.** `jobs.json` holds what will be executed: anyone who can write
  to it can run code as the gateway's user. Keep its directory private.
- **Downgrading.** An ezharness older than 1.1 can't read a job store that holds interval or host jobs, so no job
  runs there. [Cancel them before you roll back](upgrading.md#go-back-to-10).

### Get an alert when a check fails

Use a verified encrypted direct chat and a Linux gateway with Python 3. Choose a directory
outside the agent's writable folders, such as `/home/you/checks`. Replace `/home/you` with
your home directory. Each job runs with your account's permissions outside the sandbox.
Only print what you want sent to Matrix. Host job output bypasses the diagnostic log filter.

1. Save one of the scripts below in that directory. Review it before scheduling it.
2. Send the matching `!jobs host` command in your direct chat. This approves and schedules the script.
3. Send `!jobs` to find the job number. If it is 3, send `!jobs run 3` to check it now.
   A manual run reports success even when the script prints nothing.
4. Check `!jobs history 3` after the next scheduled run. A quiet success shows as `sent`.
   Each failed run sends an alert. Send `!jobs pause 3` to stop repeated alerts.

If you edit a script, cancel the old job with `!jobs cancel 3` and schedule it again.

#### Check free disk space

Save this as `disk.py`. It alerts you when less than 10% of the root filesystem is free.

```python
import shutil

disk = shutil.disk_usage("/")
if disk.free * 10 < disk.total:
    raise SystemExit(f"Low space on / ({disk.free / 2**30:.1f} GiB free)")
```

Send this to check every 30 minutes.

```text
!jobs host every 30m /usr/bin/python3 /home/you/checks/disk.py
```

#### Check a local web service

Save this as `health.py`. Set the port and path to a read-only health endpoint.
This check expects HTTP 200. It ignores response bodies and treats redirects as failures.

```python
import http.client

client = http.client.HTTPConnection("127.0.0.1", 8080, timeout=5)
try:
    client.request("GET", "/health")
    status = client.getresponse().status
except (OSError, http.client.HTTPException):
    raise SystemExit("Local health check failed or timed out")
finally:
    client.close()
if status != 200:
    raise SystemExit(f"Local health check returned HTTP {status}")
```

Send this to check every five minutes.

```text
!jobs host every 5m /usr/bin/python3 /home/you/checks/health.py
```

## Update or roll back the gateway

1. Build and check the new pair in a [staging directory](install.md#try-a-build-on-the-side).
   For rollback, use the previous installed pair.
2. Check that the bot has finished its turn with `!status`. Stop the service with
   `systemctl --user stop ezharness-gateway`. If you started the gateway by hand, stop it there.
3. From the ezharness checkout, run `./install --from-dir "$stage/bin"` to activate
   the staged pair, or `./install rollback` to select the previous installed pair.
   Start the service with `systemctl --user start ezharness-gateway` or launch it by hand.
4. Check the log for `connected to Matrix` and send `!status` from your phone.
   Open an existing chat to check that it resumes.

Your sessions, scheduled jobs, settings, and Matrix login stay where they are. If you go back to a
version from before [memory](upgrading.md#go-back-to-02), it doesn't see the
conversations you had since, unless you export them first.
The installer manages the executables. To keep what's saved, [back it up](recovery.md).

## After a restart

When you restart the bot, or the machine it's on, it tells you in every room it has talked in:

> 🔄 I'm restarting or shutting down. I'll tell you when I'm back.
>
> ✅ I'm back. You can continue.

After a crash it doesn't, unless it was working on something. No 🔄? Your service needs
[`KillMode=mixed`](messaging.md#8-keep-it-running).

ezharness saves every step of a task. If the bot crashes or is restarted in the middle of
one, it tells you in that room instead:

> 🔁 I was restarted in the middle of your last task here. Send **continue** and I'll look
> at what's done before I go on, or tell me something else. If you had messages waiting,
> send them again.

In your private chat, in auto mode, [it goes on by itself](auto-mode.md). Otherwise it waits for you. When you answer:

- **The agent knows what it did**, up to the step that was cut off. It's told to look at
  what's really there before it goes on.
- **A command that was cut off isn't repeated without asking you**, not even in auto mode,
  since it may have done its work already. That lasts until you allow it. The project's
  [check](../README.md#check-the-agents-work) is fine to run again, so that doesn't ask.
  This is about the very same command: a different one with the same effect isn't recognised.
- **Approvals and questions from before are gone.** A late **y** is just a new message.

The original progress card is marked **Interrupted** if its event ID reached the
gateway before it went down. `!stop` marks the card **Stopped**. If the connector
disconnects before confirming a final edit, the gateway can retry the edit on reconnect.
Cards posted before the upgrade or before the connector returned an event ID may still
say **Working**. Private card edits still require the original owner to be alone with
the bot in the encrypted room.

Send waiting messages again after a stop or restart. A clean shutdown and `!stop`
report how many waiting messages they discarded. `!undo` only covers edits tracked
by the running gateway.

## Phone and desk

A conversation can go on at your desk, and back on your phone. [Link your account](native-memory.md#use-it-on-your-phone)
first: until then, a chat's conversations stay in that chat.

1. Send `!stop`, if it's working.
2. At your desk, run `ezharness -r` in the bot's workspace and pick the conversation.
3. Say "continue".

The other way round, just write from your phone: the room picks up what happened at your
desk. For a conversation that started at your desk in the bot's workspace, send `!sessions`, then
`!resume` with its number.

You don't need any of this just to bring up something you said elsewhere. A linked chat
[remembers it](native-memory.md#use-it-on-your-phone), from other folders too.

**One place works on it at a time.** Meanwhile, the others say that it's *being worked on
somewhere else*. Approvals you gave with **a** (always) end when you switch.

## Commands

Start them with `!`. Element intercepts many `/` commands; `/` works in apps that let it
through.

| command | what it does |
|---|---|
| `!help` | list the commands |
| `!stop` | interrupt the current task right away (also `!cancel`). A reply that the model was working on may still cost tokens |
| `!retry` | try your last message again, after an error or `!stop`, or for a better answer. Words after it are added: `!retry keep it short`. What was already done stays done. After `!new` or a restart, send the message again instead |
| `!status` | workspace, sandbox, model and effort, the [ezllm gateway](environment.md#on-an-ezllm-gateway) if there is one, mode, whether full access is on, session, estimated context use (live during a task) and the token threshold for automatic compaction, queue, and what it's doing now |
| `!cost` | what the session used: tokens, the share from the cache, each model if there is more than one, and tool output it still holds. On ezllm, also the price |
| `!new` | start a fresh session in this room (also `!reset` and `/new`). It shows the model and effort, the context window, voice replies, the next job and reminders, and the version |
| `!mode auto`, `!mode ask`, `!mode plan` | switch [mode](auto-mode.md#modes) |
| `!permissions full` | in your verified private chat: show what [full access](../README.md#give-the-agent-full-access) does. `!permissions full yes`, or `!yolo`, turns it on, `!permissions off` turns it off. A restart turns it off too |
| `!model NAME` | switch model |
| `!effort xhigh` | how hard the model thinks: `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, or `off` for the model's own. If the model refuses a level, it uses the next one down and says so |
| `!todo` | show its task list |
| `!jobs` | your reminders, daily research and host jobs: list, add, run now or cancel |
| `!diff` | show uncommitted changes |
| `!voice on`, `off` or `auto` | [read answers aloud](voice.md#hear-the-answers): all, none, or only those to voice notes |
| `!undo` | revert its last turn's file edits (shell effects aren't tracked) |
| `!compact` | summarize older turns to free context |
| `!sessions`, `!resume N` | list sessions, or continue one |
| `!memory` | [look up, correct or forget](native-memory.md#look-something-up-correct-it-forget-it) what it remembers, in your linked private chat |
| `!project NAME` | narrow this chat's [memory](native-memory.md#use-it-on-your-phone) to one project. `!project all` undoes that |
| `!NAME` | one of [your own commands](plugins-runbook.md#commands-from-a-plugin) |

## Who it listens to

A chat that can run commands on your machine needs a tight front door. A message only
reaches the agent when all of these hold:

1. **Allowlist.** The sender is in `EZHARNESS_GATEWAY_ALLOW`. Both the gateway and the
   bridge check this. Invitations from anyone else are declined.
2. **Private room.** Everyone in the room is on the allowlist, or is the bot. Otherwise
   the bot stays silent and says why, once.
3. **Encrypted.** Messages in unencrypted rooms are refused, unless you set
   `EZHARNESS_MATRIX_ALLOW_UNENCRYPTED=1`.
4. **From a signed session.** The message comes from a session its owner verified
   (cross-signed). A stolen access token or password can't produce one.
5. **Same identity as before.** Your encryption identity is pinned the first time you
   write. If it changes, the bot stops listening until you confirm on the machine it runs
   on, with `ezharness-matrix trust` or `verify`.
   `EZHARNESS_MATRIX_REQUIRE_VERIFIED=1` goes further and requires a completed emoji
   verification.
6. **Not stale.** It arrived less than 10 minutes after it was sent. Messages sent while
   the gateway was down are skipped, not acted on late.

Edits of earlier messages and notices (such as messages from other bots) are ignored.

## Reactions and approvals

Matrix apps, including Element and Element X, send reactions **unencrypted**. So a
reaction can't be traced to your verified session: anyone holding your access token
could fake one. That is why:

- ❌ (also ✖ 👎 🚫) declines. Declining is always safe.
- ✅ (also ✔ 👍 ☑) doesn't approve. The bot answers that you need to type **y**.
- `EZHARNESS_MATRIX_TRUST_REACTIONS=1` lets ✅ approve, trusting your homeserver about who
  reacted. The bot then adds ✅ and ❌ to each request, so you answer with one tap.

## Rate limits

Most homeservers limit how fast an account can post. Synapse's default allows one
message per 5 s after a burst of 10, and many public servers use it. The gateway copes:

- Progress updates slow down as a task runs on: every 3 s at first, every 12 s after two
  minutes, and at most every 30 s.
- A progress edit that a newer one replaces is dropped instead of queued.
- The answer is sent before the final progress edit, so it never waits behind them.

On your own Synapse, you can exempt the bot (needs an admin access token):

```sh
curl -X POST -H "Authorization: Bearer $ADMIN_TOKEN" -d '{"messages_per_second": 0, "burst_count": 0}' \
  https://matrix.example.org/_synapse/admin/v1/users/@ez:matrix.example.org/override_ratelimit
```

## The connector's commands

| command | what it does |
|---|---|
| `ezharness-matrix login [--homeserver H] [--user U]` | log the bot in, set up its encryption identity |
| `ezharness-matrix verify @you:server` | verify each other with emojis |
| `ezharness-matrix trust @you:server` | accept your new identity after you reset your encryption |
| `ezharness-matrix status` | show the login, encryption state, pinned identities and rooms |
| `ezharness-matrix serve` | run the bridge (the gateway does this) |

All of them except `serve` need the gateway stopped, because only one process at a time
may use the bot's encrypted store. For a scripted login, set `EZHARNESS_MATRIX_PASSWORD`
instead of typing the password.

## Where things live

```
~/.ezharness/
  .env, config.toml            model settings, EZHARNESS_GATEWAY_ALLOW, …
  memory.sqlite3               the conversations
  connectors/matrix/           (only you can read it)
    session.json               the bot's access token and store passphrase
    store/                     the encrypted Matrix store (keys, rooms)
    pins.json                  pinned identities: user → master key
    inbox/                     downloads, until the gateway moves them
  projects/<name>/             the workspace's folder, named after its path
    sessions/chats.json        room → session
    scratch/inbox/             files you sent
    jobs.json, reminders.json  scheduled jobs and reminders
    told/                      files and tasks from other programs, until the gateway takes them
```

Treat `session.json` like a password: it lets anyone act as the bot. To revoke it, sign
the bot's "ezharness gateway" device out from any app logged in as the bot, or run
`login` again.

## Known gaps

- One workspace and one chat network per gateway. For a second project, run a second gateway with another
  bot account and another `EZHARNESS_HOME`.
- Turns run one at a time across rooms.
- A restart loses [a few things](#after-a-restart).
- If someone who isn't on the allowlist joins **in the middle of a task**, the bot takes no new
  messages and sends no files there, but that task's text answer still goes to the room. Don't
  invite others to a room you work in.
