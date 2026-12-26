# Find and manage what ezharness remembers

Use memory to look up a saved conversation, see where a fact came from, or correct it. Link your account if you want to use it from your phone.

ezharness remembers your conversations in the terminal, [browser](browser.md), and on your phone. When something
you said before matters to what you ask now, it comes up by itself, with the date and a
reference like `12#3` that leads to the original.

It works as soon as ezharness is installed, and needs no AI models of its own. Everything is
in one file on your machine: `~/.ezharness/memory.sqlite3`.

Your notes (`USER.md` and `MEMORY.md`) are separate. In the browser, use
**Sessions** to reopen an owner conversation from the same workspace. Use the
memory commands below to search or manage what the agent remembers.

## Use it on your phone

A new chat on your phone can know what you did in the terminal, and the other way round. For
that, ezharness must be sure that the chat is yours alone. Do this once:

1. Stop the gateway, then check the bot with emojis. Your Matrix app shows the request.

   ```sh
   systemctl --user stop ezharness-gateway
   ezharness-matrix verify @you:example.org
   ```

2. Tell it that this account is you. First the bot's ID, then yours:

   ```sh
   ezharness memory link-matrix @bot:example.org @you:example.org
   ```

3. Start the gateway again.

Send `!memory status` to confirm the link is verified in that chat and see the
selected project, installed search mode and indexing or learning counts.
`ezharness memory status` and `/memory status` show the current terminal project's
scope and whether the local Matrix link is configured. Verification is confirmed
from the phone.

What comes up in that chat is from all your projects, with the project's name. To narrow it to
one, name that project in your message, or choose it:

| Send | To |
|---|---|
| `!project shop` | stay with one project |
| `!project all` | go back to all of them |
| `!project` | see which it is |

A project is called after its folder. `ezharness -C ~/code/shop memory project NAME` gives it
another name. The choice is only about memory: the gateway still works in its own folder.

Until you link it, a chat only remembers itself, and doesn't see your notes. To undo the link:
`ezharness memory unlink-matrix`.

## Look something up, correct it, forget it

| What | On the phone | In the terminal | In a shell |
|---|---|---|---|
| Find something | `!memory search words` | `/memory search words` | `ezharness memory search "words"` |
| Read the original | `!memory source 12#3` | `/memory source 12#3` | `ezharness memory source 12#3` |
| Inspect a claim and its source | `!memory inspect 7` | `/memory inspect 7` | `ezharness memory inspect 7` |
| Correct it | `!memory correct 12#3 It's Tuesday.` | `/memory correct 12#3 It's Tuesday.` | `ezharness memory correct 12#3 "It's Tuesday."` |
| Forget it | `!memory forget 12#3` | `/memory forget-id 12#3` | `ezharness memory forget 12#3` |
| Delete a conversation | | | `ezharness memory delete-session ID` |

Some have a number instead, like `claim 7`. Inspect that number to see its status, project, source conversation and citation.
Explicit owner searches span the owner archive. Automatic recall follows the
project and preference scopes below.

For a long message, include the file path or several words you remember together.
Word searches use them to pick the passage you see.

If a decision changed, ask “What was our backup policy as of March 12, 2026?”
Your agent shows the latest change it can find up to that date. On an earlier decision,
`newer: 12#3` points to the message that replaced it within that period.

**Forgetting** keeps something from coming up. Word-for-word repetitions go too, and answers
that cite it. What is merely similar is listed, so that you decide. The conversation itself
still has the original.

**Deleting a conversation** removes its text from the file for good. Backups you made keep
theirs, and so does a file from an older ezharness: the command tells you where that is.

## Make it smarter

| | What you get | What it takes |
|---|---|---|
| Nothing installed | finds what was said by its words | nothing |
| **Search models** | also finds it when you use other words | 390 MB on disk, 330 MB of memory |
| **Learning, with your chat model** | learns decisions, preferences and facts, and notices when one changes | one short request per turn |
| Learning, with a local model | the same, without your chat model | 2.6 GB on disk, 6 GB of memory, a fast computer |
| [Another memory, from a plugin](plugins-runbook.md#memory-from-a-plugin) | Mem0 or Hindsight learns from your conversations too, and what it remembers comes up next to what ezharness finds | a Mem0 account or a Hindsight server, and what their models cost |

On a small computer, such as a Raspberry Pi, take the first three. Learning from preferences
is also how something you said in one project is known in the others.

**The search models.** From the ezharness folder, download the two models and ONNX Runtime,
the library that runs them. Each file is checked against the digest pinned in
`src/native_memory/model-manifest.json`.

```sh
python3 -B src/native_memory/setup.py "${EZHARNESS_HOME:-$HOME/.ezharness}" --encoders-only
```

Then check that search works.

```sh
ezharness memory doctor
```

You should see `Embedding 384 dimensions` and two cross-encoder scores. ezharness runs the
models itself, so search needs no Python packages.

**The local learning model.** It runs in Python. Leave out `--encoders-only` above, then
install its packages (with [uv](https://docs.astral.sh/uv/)).

```sh
home="${EZHARNESS_HOME:-$HOME/.ezharness}"
uv venv --python 3.12 "$home/memory-models/venv"
uv pip install --python "$home/memory-models/venv/bin/python" llama-cpp-python==0.3.16
```

**Learning with your chat model.** In `~/.ezharness/config.toml`:

```toml
[memory]
learn = "chat"
```

After each turn, your model gets that turn once more and says what to keep. A workspace's
turns only go to the model that this workspace uses.

`ezharness memory drain` retries pending turns, including those that exhausted
their attempts. `ezharness memory reindex` starts over. `ezharness doctor`
checks local setup. `ezharness memory doctor` runs the optional model checks and
can use your chat endpoint when chat learning is enabled.

## Who sees what

| Where | What comes up |
|---|---|
| Your terminal | what's from this project, and what's about you |
| Your linked private chat | everything, or what's from the project you picked and what's about you |
| Any other chat | only what was said in that chat |

**About you** is what you said in your private chat with no project picked. With
[learning](#make-it-smarter) on, so are preferences and personal facts from any project. What comes
up is sent to the model that answers.

When someone joins your private chat, it's private no more: what was on its way isn't posted,
and the chat starts over without your memory.

In other chats, the agent can't read your notes or saved conversations as files either.
**Hiding them from shell commands needs [bubblewrap](environment.md#agent-and-confinement).**
All other files in the gateway's workspace can be seen from every chat, including files you
sent.

## Coming from an older ezharness

Your conversations are taken over by themselves. To claim chats that served a shared folder, or
to go back to 0.2, see [upgrading](upgrading.md#from-02-conversations-move-into-memory).

## Coming from another agent

Your conversations with another agent can become ezharness's, with the dates they were said.
They come into the workspace you name, as yours, and ezharness learns from them like from any
other: one call to the learning model for each turn.

From **Hermes Agent**, your direct chats and terminal sessions (not cron jobs, sub-agents or
group chats). It reads Hermes's database without changing it:

```sh
python3 migrate/hermes.py --out ~/hermes-chats.jsonl
ezharness -C ~/.ezharness/workspace memory import-chats ~/hermes-chats.jsonl
```

From anything else, write one conversation per line, with times in seconds since 1970:

```json
{"id": "a-1", "title": "Garden", "messages": [{"role": "user", "text": "I planted the tomatoes.", "at": 1790845200}, {"role": "assistant", "text": "Lovely!", "at": 1790845210}]}
```

- Importing the same file again adds nothing. A conversation that changed since is left as it was.
- Of each turn, give what you said and the answer it ended with: everything given comes up.
- Notes, skills and the soul aren't conversations: copy those yourself
  ([where they go](../README.md)).

## Back it up

```sh
ezharness memory backup ~/memory-backup.sqlite3
EZHARNESS_HOME=~/new-home ezharness memory restore ~/memory-backup.sqlite3
```

Restoring needs a home that has no memory yet. The backup doesn't have the bot's login or the
link to your Matrix account. To back up everything, every night: [Back up and restore](recovery.md).

## Good to know

- It's made for English. Other languages are found by their words, without the search models'
  help. Languages that don't put spaces between words aren't found well.
- What a web page, a file or a plugin said doesn't come up by itself. Searching finds it.
- When a long conversation is shortened, its summary is kept with its date, and comes up like a
  message.
- Ask “What did we discuss last week?” to search by when you talked. The gateway uses its
  local calendar. Weeks start on Monday, and “past N days” includes today. Your agent can combine
  these periods with specific dates. It first sees each conversation of that time once, with
  when it was and how it began, then reads the ones it needs. If you ask when an event
  happened, it can search conversations from any date for the answer.
- Ask “What did you recommend for the deployment?” to recall an earlier reply with its
  citation and the question it answered. With search models enabled, the reply's sentences
  can match on their own. Earlier replies are historical evidence. Learning still draws
  user facts from user messages.
- Ask for a summary of a saved conversation by session ID. Your agent reads the allowed user messages
  and assistant replies in order, skips forgotten evidence, and cites the goals, decisions,
  outcomes, and open items it finds. It labels the summary partial if it cannot read every page.
  It reads a snapshot taken when the first page opens, so new messages wait until the next summary.
- For a question that takes many searches, your agent can hand the work to a search helper and get
  back what it counted, with references.
- A secret you typed in a chat is in that conversation. Delete the conversation to get rid of it.

**Not working?** [Messaging troubleshooting](messaging-troubleshooting.md#it-doesnt-remember-or-says-in-your-verified-private-chat)
