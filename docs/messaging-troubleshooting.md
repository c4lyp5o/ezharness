# Fix a Matrix chat problem

Start with the gateway log. Find the message or symptom below and follow the matching steps. For a read-only setup check, run `ezharness -C ~/my-workspace doctor`. You can do this while the gateway is running.

Setup: [Turn on messaging](messaging.md). How it behaves: [runbook](messaging-runbook.md).

## Read the reason

The gateway says why in its log. As a service:

```sh
journalctl --user -u ezharness-gateway -n 50
```

When you started it by hand, the reason is in that terminal. For more detail from the
Matrix bridge, add `EZHARNESS_MATRIX_LOG=info` (or `debug`) to `~/.ezharness/.env` and
restart the gateway.

## The gateway won't start

- **It stopped after an update:** stop the service, run `./install rollback` from
  the checkout, then start the gateway again. For a custom install directory, pass
  the same `--bin-dir`. [Rollback steps](messaging-runbook.md#update-or-roll-back-the-gateway)
- **`set EZHARNESS_GATEWAY_ALLOW to the Matrix IDs that may talk to the agent`**: add
  your ID to `~/.ezharness/.env` ([step 3](messaging.md#3-allow-yourself)).
- **It says that, but you did set it:** if it's in the workspace's `.env`, move it to
  `~/.ezharness/.env`. A workspace
  [can't set it](environment.md#what-a-workspace-can-set).
- **An error about `config.toml`**: see
  [settings](environment.md#when-a-setting-does-nothing).
- **`… is not a full Matrix ID like @you:example.org`**: write the whole ID, with the `@`
  and the server: `@you:matrix.example.org`.
- **`can't find ezharness-matrix`**: put both programs in the same folder
  ([step 1](messaging.md#1-check-the-install)).
- **`the Matrix connector isn't logged in yet`**: run
  [step 4](messaging.md#4-log-the-bot-in).
- **`… is in use by another ezharness-matrix (is the gateway running? stop it first)`**:
  a gateway is already running, perhaps as the service. Stop it with
  `systemctl --user stop ezharness-gateway`, or stop the one in your other terminal.

## Login fails

- **`can't reach a Matrix homeserver at …`**: check the address. Try the full URL
  (`--homeserver https://matrix.example.org`). Open
  `https://matrix.example.org/_matrix/client/versions` in a browser: it should show a
  list of versions.
- **`login failed`**: wrong name or password. Use the bot's short name (`ez`) or its full
  ID, and the bot's password, not yours.
- **`setting up cross-signing failed`** or **`cross-signing is still incomplete`**: run
  `login` again. If it prints a link, open it and approve the reset there.

## The bot doesn't join my chat

- **Check the ID you invited.** It must be the bot's full ID, exactly.
- **Check the allowlist.** Invitations from IDs not in `EZHARNESS_GATEWAY_ALLOW` are
  declined (`declined an invite from …` in the log).
- **Is the gateway running?** The log should show `connected to Matrix as …`. An
  invitation sent while it was down is picked up when it starts.

## The bot ignores my message or explains why

The bot answers with **⚠️ I can't act on that:** and a reason, once per reason and room:

- **`this room isn't end-to-end encrypted`**: start a new direct chat. Element encrypts
  direct chats unless you turned that off.
- **`it came from a session you haven't verified`**: verify the session you're writing
  from, from another session of yours. If you never set up recovery (secure backup), do
  that first ([step 5](messaging.md#5-check-your-own-app)).
- **`your encryption identity changed since we first talked`**: did you reset your
  encryption, or set up recovery from scratch? If so, run
  `ezharness-matrix trust @you:matrix.example.org` with the gateway stopped. If you
  didn't, someone may be using your account: don't trust it, and change your password.
- **`there are people in this room who aren't on my allowlist`**: talk to it in a direct
  chat, or remove them from the room.
- **⚠️ `no model configured: set EZHARNESS_MODEL`**: the model settings are only in a
  project's `.env`, or the model ID is missing. Put the [model settings](environment.md#model)
  in `~/.ezharness/.env` or the gateway's service environment, then restart the gateway.
- **⚠️ `This conversation is being worked on somewhere else`**: it's busy in the terminal, browser,
  or another room. Wait or stop it there using Esc, **Stop**, or `!stop` respectively. Then send
  your message again. `!new` starts a new conversation instead.
- **🔁 `I was restarted in the middle of your last task`**: see
  [after a restart](messaging-runbook.md#after-a-restart).
- **⚠️ `the model didn't take the picture`**: your model can't see, or not that picture. See
  [pictures](messaging-runbook.md#pictures).
- **📎 … ❌ `was not sent`**: the reason follows. If it's about the size, your homeserver accepts
  less than that: ask for a smaller file or a zip.
- **`files can't be sent here`**, or the agent says it can't send files: the connector is older than
  ezharness. Update [both programs](messaging-runbook.md). In a terminal there's no need: the file is
  in your workspace.
- **No answer at all, and no warning?** Check the log:
  - `skipped a message … sent while I was offline` means it arrived more than 10 minutes
    late. Send it again.
  - Nothing in the log means the message isn't reaching the bot. Check the allowlist and
    the room.

## It doesn't remember, or says "in your verified private chat"

The chat isn't linked to you yet, or ezharness can't be sure that it's yours alone:

1. Follow [these steps](native-memory.md#use-it-on-your-phone), from the start.
2. With the gateway stopped, `ezharness-matrix status` should say `(verified)` after your ID.
3. Only you and the bot may be in the chat, also as invited.

Is something from another project missing? Send `!project` to see which one it uses, and
`!project all` to use all of them.

## ✅ doesn't approve

That's on purpose: reactions aren't encrypted, so they can't prove it was you. Reply
**y** instead. To approve with one tap anyway, see
[reactions](messaging-runbook.md#reactions-and-approvals).

## A voice note didn't transcribe, or the answer isn't spoken

Run `ezharness voice` to see whether an app is chosen and enabled, and check bubblewrap. A Matrix
audio attachment needs to be sent using the voice recorder to trigger transcription.
[Voice note setup and errors](voice.md#if-something-fails)

## A scheduled digest didn't arrive

- **`Scheduled jobs need an encrypted direct chat and a connector that supports them.`** Use an
  encrypted two-person Matrix chat and update both ezharness programs.
- **`Scheduled research needs bubblewrap and an approved Tavily, Firecrawl, feeds or weather plugin.`**
  [Add one](plugins-runbook.md#plugins-that-come-with-ezharness) and run `/sandbox` in the gateway's workspace.
- **`failed` in `!jobs` with no digest:** look for `private_send failed` in the gateway's log.
  Verify the room still has only you and the bot, both joined, and that your Matrix identity still
  matches the bot's pin.
- **The bot was offline or busy at the scheduled time:** check the next daily time with `!jobs`.
  [Scheduled jobs](messaging-runbook.md#scheduled-jobs)

## Answers are slow

- **The progress message updates but the answer takes a while:** the model is slow, not
  the chat. `!status` shows the model and how full the context is.
- **Messages arrive in bursts, seconds apart:** your homeserver is rate-limiting the bot
  ([rate limits](messaging-runbook.md#rate-limits)). Exempt the bot if it's your server.
- **⏳ on your message:** another room's task is running. It starts when that one ends,
  or send `!stop` in the other room.

## `sync failed … retrying` in the log

The connection to your homeserver dropped. The bridge retries on its own, waiting a
little longer each time (up to a minute), so nothing needs doing unless it keeps going.

**`the bot was logged out`** means its access token is gone: someone signed out its
device, or its password changed. Stop the gateway, log in again
([step 4](messaging.md#4-log-the-bot-in)), and start it.

## Start over

This forgets the bot's login, encryption keys and pinned identities. Your sessions and
workspace are not touched.

```sh
systemctl --user stop ezharness-gateway
rm -rf ~/.ezharness/connectors/matrix
```

Then do [step 4](messaging.md#4-log-the-bot-in) again and start the gateway. Your app may
warn once that the bot's identity changed: that's expected after a fresh login.
