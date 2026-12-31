# Let other programs and agents reach your bot

Your bot can get files and tasks from other programs on its computer: a script, or another AI agent
such as Claude Code. There are two commands:

| Command | What it does |
|---|---|
| `ezharness send FILE "NOTE"` | posts a file in your private chat. Your bot isn't asked, so it costs nothing |
| `ezharness tell "MESSAGE"` | gives your bot a task. It answers in your private chat |

You see every file, message and answer in your private chat.

You need:

- ezharness 1.2 or newer, with the [Matrix gateway](messaging.md) running.
- Your Matrix account [linked to your memory](native-memory.md#use-it-on-your-phone), and at least one
  message from you in your encrypted direct chat since then.

## Send yourself a file

Run this on the computer that the bot runs on, with a file of yours:

```sh
ezharness send ./app.apk "The new build"
```

You should see `Sent. app.apk is in the owner's private chat now.`, and the file in your chat. A file can be up to
50 MB, or less if your Matrix server's limit is lower. To send a folder, make a zip of it first.

Your bot learns that you got the file, but it doesn't get the file itself.

## Give your bot a task

Put the message in quotes:

```sh
ezharness tell "Say hello, and tell me what you're working on"
```

You should see that the bot has the task. The message and the answer come in your chat. If the bot is busy, it finishes
that first.

To get the answer in the terminal too, add `--wait`:

```sh
ezharness tell --wait "Which projects are in your workspace?"
```

It waits until the bot is done, also when the bot is waiting for your answer in the chat.

The bot can only open files in its own workspace. Put a file there first if the task is about it.

## From another computer

Use SSH. Put the whole command in single quotes, or SSH drops the quotes around the message:

```sh
ssh you@example.com '~/.local/bin/ezharness tell --wait "Is there enough free disk space?"'
```

`-` reads the message from standard input. That's the safest way for a long message, or one with quotes in it:

```sh
printf '%s\n' "Here's what's new: it's faster." | ssh you@example.com '~/.local/bin/ezharness tell -'
```

For a file, copy it there first:

```sh
scp app.apk you@example.com:/tmp/app.apk
ssh you@example.com '~/.local/bin/ezharness send /tmp/app.apk "The new build"'
```

## Teach your other agent

Paste this into the instructions that your other agent reads, such as `~/.claude/CLAUDE.md` or a project's `AGENTS.md`:

```markdown
## My ezharness bot

I have a personal bot (ezharness) that I talk to in a private Matrix chat. You can reach it, and me, from the shell:

- Send me a file: `ezharness send FILE "NOTE"` (up to 50 MB).
- Give the bot a task: `ezharness tell "MESSAGE"`. The answer goes to my chat.
- Give it a task and read the answer: `ezharness tell --wait "MESSAGE"`. This can take many minutes, so run it in the background.
- Long text, or text with quotes: `ezharness tell - < message.txt`.

Say who you are and what you need in the message: the bot doesn't see our conversation, and can only open files in its
own workspace. I see everything you send. The bot knows that it isn't from me, so it can't approve anything. Only use
this when I ask you to. Exit code 0 means it worked. 1 means it didn't, and the error says why. Don't send it again
before you've read that. More: `ezharness tell --help`.
```

If the bot runs on another computer, change the commands to the SSH ones above.

Then ask your other agent: "Send me README.md through my bot." You should get the file in your chat.

## What a program can and can't do

- **It doesn't speak for you.** Your bot is told that a program wrote the message. The
  [safety check](auto-mode.md) doesn't count it as your word, nor what you allowed before it came. So a push, a
  deletion or anything else that needs your OK is left for you, and the bot says so in the chat. Reply there to
  allow it.
- **Admin commands ask you.** That's also so if you allowed service changes for the session: that ends when a
  program's task starts.
- **Full access is the exception.** While you have it on in that chat, nothing asks, and that includes a program's task.
- **Only your own account can use it.** Programs of other users can't reach it, and neither can the bot's own commands
  in its sandbox.
- **Nothing starts unseen.** If the message can't be posted in your private chat, the bot doesn't get it.

A program can read the answer to `--wait`, and your bot knows you. Only let programs use this that you'd trust with
what's in your chat.

## When it doesn't work

| You see | Do this |
|---|---|
| `no gateway runs with the home folder …` | Start the gateway. If it's from before version 1.2, update and restart it |
| `more than one gateway runs` | Add `-C` and the workspace of the one you mean: `ezharness -C ~/my-workspace tell "…"` |
| `there's no private chat with the owner yet` | [Link your account](native-memory.md#use-it-on-your-phone), then write to the bot in your direct chat once |
| `put the text after … in quotes` | Quote the message. Over SSH, put the whole command in single quotes too |
| `ezharness: command not found`, over SSH | Use the full path: `~/.local/bin/ezharness` |
| `the connection to the chat is down` | Wait a minute and try again. [Chat troubleshooting](messaging-troubleshooting.md) |
| `the gateway stopped or restarted before this was done` | Look in the chat first: it may have arrived |

## How it works

`ezharness send` and `tell` put the request in a folder that only your account can read, in
`~/.ezharness/projects/`. The gateway looks there several times a second. It posts the message in your chat, waits until
your Matrix server has it, and then gives it to the bot as a task of its own. A task never mixes with the one you gave. At
most 20 wait at a time, and `!stop` drops those too. Tasks that wait are lost when the gateway restarts, and `--wait`
reports that.

Memory keeps the bot's answer, but doesn't learn from what the program wrote.
