# Write a chat connector

Implement this protocol to connect ezharness to another chat network. Use the message tables below when writing or testing a connector.

A connector bridges a chat network and `ezharness gateway`. The gateway starts
it as a child process and they exchange **one JSON object per line**: the
gateway writes to the connector's stdin, the connector writes to its stdout.
Anything on stderr goes to the gateway's log as-is. The Matrix connector
(`connectors/matrix`) is the reference implementation, but a connector can be
written in any language. To use yours, ship it as a [plugin](plugins.md).

The gateway owns everything about the agent: conversations, sessions,
approvals, commands (`!stop`, `!status`, …) and formatting. A connector only
moves messages, and enforces what it can about who is talking.

## Lifecycle

1. The gateway starts the connector as `<program> serve --state <dir>`. When
   bubblewrap is available, it runs sandboxed (a [plugin's](plugins.md) connector never
   runs without it):
   - the network is available
   - `<dir>` is the only writable place, and `/tmp` is private
   - your home and the workspace are hidden, except the program itself, or the plugin's
     folder
   - the environment is empty except `PATH`, `HOME=<dir>`, locale settings,
     `RUST_LOG`, and the connector's own settings: `EZHARNESS_MATRIX_*`, or
     `EZHARNESS_PLUGIN_<NAME>__*` for a plugin's
2. The gateway sends `hello`. The connector logs in and sends `ready`.
3. Messages flow both ways.
4. On shutdown the gateway sends `shutdown`, then waits 3 s before killing the
   process. If the connector exits on its own, the gateway restarts it with
   backoff (1, 2, 5, 10, 30, 60 s).

Unknown fields and unknown `type`s must be ignored on both sides.

## Gateway → connector

| type | fields | expects |
|---|---|---|
| `hello` | `protocol: 1`, `allow: [user ids]`, `name: string` (the agent's display name), `voice?: bool` (the gateway wants marked voice notes) | `ready` |
| `send` | `req`, `chat`, `text` (Markdown), `notice?: bool` (an informational message that shouldn't notify), `thread?: id` (post in the thread under that message; only sent when `ready.threads`), `owner?: id` (post it under the conditions of `private_send`; only sent when `ready.owner_only`) | `sent` with the new message id, or `error` |
| `private_send` | `req`, `chat`, `owner`, `text` (Markdown). Used for scheduled job replies, digests and reminders when `ready.jobs` | `sent` or `error` |
| `private_voice` | `req`, `chat`, `owner`, `path` (a copy in your folder, Ogg Opus), `duration` (ms). Post it as a voice note, under the conditions of `private_send`. Only sent when `ready.voice` | `sent` or `error` |
| `file` | `req`, `chat`, `path`, `name`, `mime` (post this file; only sent when `ready.files`), `owner?` (as for `send`) | `sent`, or `error` with the reason, which the agent sees |
| `edit` | `req`, `chat`, `id`, `text`, `notice?`, `owner?` (as for `send`) | `sent` (optional) |
| `react` | `req`, `chat`, `id`, `key` (an emoji) | `sent` (optional) |
| `typing` | `chat`, `on: bool` | — (keep the indicator alive until `on: false`) |
| `read` | `chat`, `id` | — (read receipt) |
| `shutdown` | | exit |

`req` is a number chosen by the gateway; echo it back in `sent` or `error`.

## Connector → gateway

| type | fields |
|---|---|
| `ready` | `protocol: 1`, `account` (the bot's own id), `network` (display name, e.g. `"Matrix"`), `max_len` (longest message text, in characters), `reaction_approvals?: bool` (reactions are normally `trusted`, so the gateway offers ✅/❌ on approvals), `threads?: bool` (`send` can post in threads), `files?: bool` (it can post files), `jobs?: bool` (it supports `private_send`, Matrix only), `voice?: bool` (it supports `private_voice`), `owner_only?: bool` (`send`, `edit` and `file` go by `owner`. Without it, private memory chats get plain replies by `private_send`, and no progress cards or files) |
| `message` | `chat`, `from`, `id`, `text`, `files?: [{path, name, mime}]`, `private?: bool` (from an authenticated sender in an encrypted two-person room. Jobs, reminders and voice notes need it), `voice?: bool` (a marked voice note), `verified_dm?: bool` (from a verified sender's device, in an encrypted two-person room. Only the Matrix connector's is believed) |
| `reaction` | `chat`, `from`, `id` (the message reacted to), `key`, `trusted?: bool` |
| `joined` | `chat`, `by` (joined at an allowed user's invitation; the gateway says hello) |
| `sent` | `req`, `id` |
| `error` | `req?`, `message` |
| `log` | `level` (`info`/`warn`/`error`), `message` |

## Security expectations

The gateway checks `from` against its allowlist for every message and
reaction. Connectors must do their part as well:

- **Allowlist.** Only forward events from users in `hello.allow`, and decline
  invitations from anyone else.
- **Private chats only.** Don't forward from chats where someone who isn't
  allowed can read along.
- **Authenticity.** Where the network supports it, check that a message really
  comes from the user. The Matrix connector requires end-to-end encryption, a
  device signed by its owner, and the identity pinned on first contact.
- **Reactions.** Set `trusted: true` only when you authenticated the reaction
  as strongly as a message. An untrusted reaction can decline an approval but
  never grant one. On Matrix, apps send reactions unencrypted, so they are
  untrusted unless the operator opts in.
- **Files.** Download attachments into `<state>/inbox/` and pass their paths.
  The gateway moves them into the agent's scratchpad, in `scratch/inbox/`, and
  ignores any path outside your inbox. A `mime` that starts with `image/` makes the agent
  [look at it](messaging-runbook.md#pictures).
- **Files for the user.** `file` gives you the path of a copy in `<state>`, which the gateway
  deletes once you answer. Before you post it, check again that the chat is private and
  encrypted: someone may have joined since the task began.
- **Voice notes.** When `hello.voice` is set, mark recognized Matrix voice notes with
  `voice: true`. Save encrypted notes from authenticated direct chats under
  `<state>/inbox/voice-*`. The gateway opens and removes that temporary file. An empty
  file list reports an unavailable or rejected recording. Both voice fields default to false.
- **Scheduled jobs.** Both `jobs` and `private` default to false. When handling `private_send`
  or `private_voice`,
  verify the owner is still allowed and matches their pinned identity. Check current encryption
  and membership, including invites, before sending. Require the bot and owner to be the only
  people in the room. Return an error if any check fails.
- **Stale messages.** Don't forward messages that are old by the time they
  arrive, for example ones sent while the gateway was down. Acting on a stale
  instruction is worse than ignoring it.
