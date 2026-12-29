# Use ezharness in your browser

Send tasks, reopen saved sessions, and inspect tool output from a browser on the
same computer as ezharness. You need [ezharness installed](install.md), a
[configured model](../README.md#3-connect-a-model), and a project folder.

## 1. Start the browser interface

Run this in a terminal. Use the path to your own project folder.

```sh
ezharness web -C ~/code/my-app
```

You should see `Open this file in your browser:` followed by the path to
`open.html` on its own line. Copy that path into your browser's Open File dialog.
Keep the terminal running.
The page should show **Sessions**, a message box, and **Artifacts**. The
browser opens in the dark ez theme. Use the **Light theme** button in the
header to switch palettes. The setting applies when you reload that server's
page. Everything the page needs comes with ezharness, so it works offline.

## 2. Send a task

Enter a message and choose **Send**. Replies stream as plain text. Finished
replies display Markdown headings, tables, and code blocks. Choose **Copy code**
to copy a block. On a narrow
screen, use the **Sessions** and **Artifacts** buttons to open those panes.

The browser starts in **Ask** mode. When an action needs your approval,
review the request and choose **Allow once** or **Deny**. Use the **Mode** menu
to switch between Ask, Plan, and Auto. [What the modes do](auto-mode.md#modes)

While you decide, the composer shows **Waiting for approval**, and the tab's
title says **Approval needed**, so you see it from another tab. The request takes
the keyboard focus unless you're typing a message. **Deny** skips the requested
action. Earlier changes stay in place.

Screen readers announce each reply, question and approval request as it arrives.

Send `/jobs` to see your bot's reminders and scheduled jobs, or `/cost` for the tokens this session used. Neither uses
the model. Your [own commands](plugins-runbook.md#commands-from-a-plugin) work too. The terminal's other commands don't.

Use the **Effort** menu to set how hard the model thinks, from **Minimal** to
**Max**. **Default** leaves it to the model. Higher effort is slower and uses
more tokens. It applies from your next message.

The **Access** menu turns on full access: no sandbox, approvals, safety check or workspace
limits. Choose **Full access**, read the warning, tick **I understand the risk**, then choose
**Turn on full access**. The menu turns red while it is on. Choose **Sandboxed** to turn it
off, even while the agent is working. It ends when ezharness restarts.
[What full access does](../README.md#give-the-agent-full-access)

Choose **Stop** to interrupt the current task. Send a message to continue or
change direction. If a reopened session was cut off, choose **Continue
interrupted turn** to pick up where it stopped. Use
**New** to start a separate session. In **Sessions**, type part of a title
in **Filter sessions** to find an earlier conversation. Press ↓ to move from
the filter to the first match.

## 3. Inspect output

The conversation header shows the **Release** ID when you install with
`./install` on Linux. Compare it with the installer output or Doctor when checking an update
or rollback.

Open **Artifacts** to preview retained tool output for the selected session.
Long tool results appear here when ezharness saves them for later reading.
Choose **Copy** to copy the preview text, or **Download** to save the original
retained output. Long previews can be shortened on screen.

Under **Activity**, choose **View diff** next to an edit to see additions,
deletions and line numbers from the latest turn. Use **Hide unchanged** to
focus on the changes. Copy and download include the context shown in the
full diff preview.

The pane displays text and edit diffs. For other project files, use your
editor or file manager.

## 4. Export a transcript

Choose **Export** in the conversation header to download a Markdown file with
the messages displayed in the current conversation. Wait for the turn to finish
before exporting its reply. Use **Artifacts** to download retained output or a diff.

## Use it from another device

On a server without a screen, or from your phone, let the browser interface
listen on the network. Anyone with the access key can use the agent. Requests
travel unencrypted, so use a network you trust, such as your home network or a VPN.

1. Start it with `--listen` and the address to listen on. `0.0.0.0` means every
   network this computer is on.

   ```sh
   ezharness web -C ~/code/my-app --listen 0.0.0.0:8765
   ```

2. Open one of the addresses it prints on your other device. By default the
   link includes a temporary access key. If you set a [fixed key](#keep-the-same-access-key),
   paste it into the connection screen.

You should see the same page as on this computer.

If a firewall blocks the port, or you're not on a trusted network, leave out
`--listen` and use an SSH tunnel instead. Run this on your other device, then
open the address from the `open.html` file on the server:

```sh
ssh -L PORT:127.0.0.1:PORT you@my-server
```

Use the same port number on both sides: the page checks it.

## Serve it on an HTTPS domain

Use an HTTPS reverse proxy on the same machine, or on a private network that
can reach the browser server. Start ezharness with the origin visitors will
open, including the HTTPS port if it differs from 443.

```sh
ezharness web -C ~/code/my-app --public-origin https://ezharness.example.com
```

The backend listens at `127.0.0.1:8765` by default in this mode. Use `--listen`
if the proxy needs another address or port. For a proxy in a separate
container, keep the backend port on a private network that the proxy can reach.

Route the whole hostname to the backend. Keep the public `Host` header and
forward the original `Origin` and `Authorization` headers.

| Proxy | Configure |
|---|---|
| Traefik | Use an HTTPS router and an HTTP backend. Leave `passHostHeader` enabled. |
| Caddy | Use `reverse_proxy 127.0.0.1:8765` in the HTTPS site's block. |
| nginx | Use `proxy_pass http://127.0.0.1:8765;` and `proxy_set_header Host $http_host;` inside `location /`. |

Open the printed `open.html` file to connect. It opens the public URL with the
current access key. On another device, open the public URL and paste the private
link or its key into **Access key or private link**, then choose **Connect**.
You can also transfer the launcher privately and open it on that device.

## Keep the same access key

Set a fixed key if you want your browser to reconnect on the same address
after a server restart. Generate a key of 64 random characters using
`0`–`9` and `a`–`f`. Save it in your password manager.

1. Add `EZHARNESS_WEB_ACCESS_KEY` to your profile's `.env`, normally
   `~/.ezharness/.env`, and set its value to the key.
2. Restart `ezharness web` with the same public URL or listen address.
3. Open the URL, paste the key into **Access key or private link**, and choose
   **Connect**. The browser remembers the key in that tab.

The same key works after a restart. If the key is shared or lost, replace it
in your profile and restart the server. An empty setting restores a new random
key at each start.

## 5. Stop the browser server

Press Ctrl+C in the terminal where you ran `ezharness web`. The server stops
and removes the launcher. If you only closed the browser tab, open the same
`open.html` again. After stopping the server, run `ezharness web` again for a
new launcher, then reopen your conversation from **Sessions**.

## Use the keyboard

| Shortcut | Action |
|---|---|
| Alt+Shift+S | Open or focus **Sessions** |
| Alt+Shift+A | Open or focus **Artifacts** |
| Alt+Shift+C | Return to the message box |
| ↑ / ↓, Home / End | Move between items in a focused list |
| Enter | Open the focused item |
| Esc | Close a focused preview or a narrow-screen pane |

## Not working?

| You see | Do this |
|---|---|
| **Connection lost. Retrying…** | Leave the tab open. The browser keeps your draft and checks for the server. A network outage can leave the task running on the server. |
| **Server restarted** | Choose **Reopen session**, or find the previous task in **Sessions**. Choose **Continue interrupted turn** if it appears. |
| **Your draft was kept** | Check the conversation before sending again. The server may already have received your message. |
| **Connect to ezharness** | Open the current launcher or paste its private link or access key. |
| **Your access key expired** or **Your access key was rejected** | Get the launcher or key from the currently running server and try again. |
| `Open the browser launcher printed by ezharness to connect.` | Open the `open.html` file named by the running command. |
| The browser says it can't connect | Run `ezharness web` again and open the new launcher. From another device, check that you started it with `--listen` and that a firewall allows the port. |
| `This interface is available from its local URL.` | Over an SSH tunnel, use the same port number on both sides. |
| `Open the configured public URL to use this interface.` | Open the launcher for this server. Check that the proxy preserves the public `Host` and that the browser URL matches `--public-origin`. |
| `This artifact is no longer available.` | Check that you are in the right session. Older retained output may have been removed. |
| A model or key error | Check the provider, model ID, base URL and key in [Model settings](environment.md#model). [Run Doctor](doctor.md) to check your local setup. |

## How it works

The server starts only with `ezharness web`. Without `--listen` it listens only
on your own computer and accepts only its own address, so other websites can't
reach it. The private launcher holds the browser access key. By default the
server generates a new key at each start. Requests to the agent need that key.
Keep the key and launcher private.

The browser uses the same workspace, sandbox, model settings and saved owner
sessions as the terminal. Each server works in the folder you chose at startup.

**More:** [Settings](environment.md) · [Saved conversations](native-memory.md)
