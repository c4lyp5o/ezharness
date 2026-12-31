# Chat with ezharness on Matrix

Set up a separate bot account, then open an encrypted direct chat from your Matrix app.

Message your agent from your phone. `ezharness gateway` runs the agent in one project
folder and talks to you over [Matrix](https://matrix.org), end-to-end encrypted. It
has the same jail, sandbox and modes as the terminal.

Follow this page from top to bottom. It takes about 15 minutes. You need:

- ezharness installed, with a model that answers in the terminal ([quick start](../README.md#quick-start)).
- A Matrix account of your own, and a Matrix app where you're signed in, like Element or Element X.

Run every command as **yourself, not root**.

## 1. Check the install

Both programs must be on your `PATH`, from the same release.

```sh
ezharness --version
ezharness-matrix --version
```

You should see two version lines. If you see `command not found`, [install](install.md) first.

## 2. Create an account for the bot

The bot needs **its own account**. Don't use yours: whoever holds the bot's login can
read what the bot reads. Pick a name, such as `ez`. Its full ID is then `@ez:` plus your
server's name, like `@ez:matrix.example.org`.

Make the account the usual way for your server:

- **Continuwuity or conduwuit:** in your server's admin room, send:

  ```
  !admin users create-user ez
  ```

  The reply contains the password.

- **Synapse:** on the server, run the following. Answer **no** when it asks to make the
  user an admin.

  ```sh
  docker exec -it synapse register_new_matrix_user -c /data/homeserver.yaml http://localhost:8008
  ```

- **A public server** (matrix.org or any other): sign up in a private browser window at
  [app.element.io](https://app.element.io), so you stay signed in as yourself in your
  normal window.

Keep the password handy for step 4. ezharness never stores it.

## 3. Allow yourself

Open `~/.ezharness/.env` (create it if it isn't there) and add your own Matrix ID:

```sh
EZHARNESS_GATEWAY_ALLOW=@you:matrix.example.org
```

Only the IDs listed here can talk to the agent. List several by separating them with
commas. The gateway won't start without this line. It can't go in the workspace's own
`.env`, because the agent can write there.

The same file holds your model settings, which the gateway needs in any project folder.
If your model is only set in a project's `.env`, put its settings here too.
Follow [Connect a model](../README.md#3-connect-a-model) for OpenAI-compatible
or Anthropic endpoints. Copy any custom base URL or provider key variable
your setup uses.

Then make the file readable only by you:

```sh
chmod 600 ~/.ezharness/.env
```

## 4. Log the bot in

Replace the server and the bot's name with yours:

```sh
ezharness-matrix login --homeserver matrix.example.org --user ez
```

It asks for the bot's password. Then it:

- logs in as a new device called "ezharness gateway"
- sets up the bot's encryption identity, so your app trusts the bot
- saves the login in `~/.ezharness/connectors/matrix/`

It ends with `Encryption is set up`. If it doesn't, see
[troubleshooting](messaging-troubleshooting.md#login-fails).

## 5. Check your own app

The bot only accepts messages from sessions you have verified. In Element, open
**Settings → Security & Privacy** (in Element X: **Settings → Encryption**). You should
see that your session is verified and that recovery (secure backup) is set up. If not,
set it up there first: it takes a minute and you need it for encrypted chats anyway.

## 6. Start the gateway

Choose a folder for the bot’s files and projects. Its file tools work within this folder. Shell commands follow the sandbox rules shown by Doctor. Pick a folder that contains only projects you want the bot to work on.

```sh
mkdir -p ~/my-workspace/projects
ezharness -C ~/my-workspace doctor
ezharness gateway -C ~/my-workspace
```

To tell it how to use the folder, put an `AGENTS.md` in it. ezharness reads it into the
agent's instructions. For example: "Put each project in `projects/<name>/`. Never push
unless I ask." A project's own `AGENTS.md` can also name a
[check](../README.md#check-the-agents-work), which runs when the agent is done.

You should see `connected to Matrix as @ez:…` with your bot's ID. Check the
workspace and model shown above it, then leave the terminal running.

## 7. Say hello

In your Matrix app, start a new chat with the bot's ID (`@ez:matrix.example.org`).
Element encrypts direct chats on its own.

You should see `👋 Hi, I'm …` in the chat. Send `!status` and check the reported
workspace and mode. Then send “Reply with hello.” You should receive a new
message from the bot. If either reply is missing, check [the chat troubleshooting
steps](messaging-troubleshooting.md#the-bot-ignores-my-message-or-explains-why).

When it asks to run something risky, reply **y** to allow it or **n** to decline. **s**
allows the same kind of thing for the rest of that turn. You can also reply with what it should do instead. Send `!help` for the commands.

Send `!stop` to stop a running task. After an error, send `!retry` to try your last message again. If it fails the same way, send `!new` to start a fresh session. Send a new message to continue or change
direction. After a restart, the bot tells you whether it has resumed or is
waiting. Send `continue` when it asks you to pick up an interrupted task.

## 8. Keep it running

So it starts with your computer and comes back after a crash, make it a systemd user
service. If you chose another workspace in step 6, change `%h/my-workspace` (`%h` is your home
folder):

Press Ctrl+C in the terminal from step 6 before starting the service. Only one
gateway can use the bot's login at a time.

```sh
mkdir -p ~/.config/systemd/user
cat > ~/.config/systemd/user/ezharness-gateway.service <<'EOF'
[Unit]
Description=ezharness gateway (Matrix)
After=network-online.target

[Service]
ExecStart=%h/.local/bin/ezharness gateway -C %h/my-workspace
Restart=on-failure
RestartSec=5
KillMode=mixed

[Install]
WantedBy=default.target
EOF
systemctl --user daemon-reload
systemctl --user enable --now ezharness-gateway
```

`KillMode=mixed` lets the bot say in chat when it's restarting.

To keep it running while you're logged out, run this once:

```sh
loginctl enable-linger "$USER"
```

Read its log:

```sh
journalctl --user -u ezharness-gateway -f
```

## Optional: verify each other

Without this step, the bot already refuses anyone whose identity changes after your first
message. Verifying adds the green shield in your app, lets you turn on
`EZHARNESS_MATRIX_REQUIRE_VERIFIED=1`, and comes before [sharing memory](native-memory.md#use-it-on-your-phone)
between your phone and your terminal. It needs the gateway stopped:

```sh
systemctl --user stop ezharness-gateway
ezharness-matrix verify @you:matrix.example.org
```

Accept the request in your app. Both sides show seven emojis; if they match, type **y**
in the terminal and confirm in your app. You should see `Verified` and your
Matrix ID in the terminal. Then start the gateway again:

```sh
systemctl --user start ezharness-gateway
```

Send `!status` again from the direct chat. You should receive the bot's status.

## Later

- **Let it remember what you did in the terminal:** [link your account](native-memory.md#use-it-on-your-phone).
- Send `!status` to see how much context this chat uses and when older messages may be
  summarized. The threshold leaves room for replies. Use `!cost` for cumulative usage.
- [Set up a silent disk or HTTP check](messaging-runbook.md#get-an-alert-when-a-check-fails)
  to hear about failures without a message on every successful run.
- **Get reminders:** ask in your own words, like "remind me to call the dentist tomorrow at 9".
  [More about reminders](messaging-runbook.md#reminders)
- **Schedule a daily digest:** enable [web search](search.md), then send
  `!jobs add 07:00 +08:00 Find today's AI news and send me the highlights` in your encrypted direct
  chat. Use `!jobs` to see it. [How scheduled jobs work](messaging-runbook.md#scheduled-jobs)
- **Let another program or agent send you a file, or give your bot a task:**
  [`ezharness send` and `ezharness tell`](other-agents.md).
- **Send voice notes, and hear the answers:** [choose apps for them](voice.md). They're off until you do.
- **Send PDF and Office files, or ask for the news or the weather:** add the
  [plugins that come with ezharness](plugins-runbook.md#plugins-that-come-with-ezharness).
- **Update ezharness:** see [update or roll back the gateway](messaging-runbook.md#update-or-roll-back-the-gateway).
- **Use another workspace:** change the folder after `-C` in the service file, then
  run `systemctl --user daemon-reload` and `systemctl --user restart ezharness-gateway`.
- **Log the bot in again** (for example after you changed its password): stop the
  gateway, run step 4, then start the gateway.
- **You reset your own encryption:** the bot stops listening to you, on purpose. Stop the
  gateway, run `ezharness-matrix trust @you:matrix.example.org`, then start the gateway.
- **Stop it for good:** `systemctl --user disable --now ezharness-gateway`.
- **Every setting:** [environment.md](environment.md)

**Not working?** [Troubleshooting](messaging-troubleshooting.md) · **How it works:** [messaging runbook](messaging-runbook.md)
