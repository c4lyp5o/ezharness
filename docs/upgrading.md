# Upgrade from an older version

Install the new version the usual way ([update](install.md#update)), then do what applies to you
below. Each section names the version it's about.

## From 1.1 to 1.2: admin commands wait for you

`sudo` and commands that change services or containers, such as `systemctl restart` and `docker compose up`, now ask you
each time. Before, the safety check could answer in auto mode.

- **In chat or the terminal:** answer **y** or **n** when it asks. The task waits until you do.
- **With `ezharness -p`:** add `--yes` if your script needs such a command. `--yes` approves everything else too.
- **To restart the same services often:** ask for the restart in plain words, and answer **a** to allow it for the session.
  SSH, Docker, networking and the like still ask each time, as they could lock you out.
  [How it works](auto-mode.md#check-your-linux-server)

Your settings, chats and jobs stay as they are.

## From 1.0 to 1.1: smaller backups

Backups now have your chats, memory, settings, plugins and skills. They no longer have the files in your workspace,
the agent's scratch files, the browser's logins or the phone's connection. **Copy what you need from
`~/.ezharness/workspace` somewhere else first.** Then set the backup up again, with the folder you use now:

```sh
./backup setup /mnt/my-drive/ezharness-backups
```

Backups you already have can still be restored.

## From 0.6 to 1.0: the backup script

If you use the nightly backup, set it up again with the folder you use now. The new script leaves out build output
again, so backups are smaller.

```sh
./backup setup /mnt/my-drive/ezharness-backups
```

## Use the browser or switch to Anthropic

Your existing model configuration uses the OpenAI-compatible API by default.
To switch to Anthropic, follow [Connect a model](../README.md#3-connect-a-model).
Update or remove any custom base URL you used with the previous provider.

To open existing owner sessions in the browser, follow the [browser guide](browser.md)
and choose the same workspace you used in the terminal.

## Each workspace's things move to ~/.ezharness/projects

A workspace kept its notes, skills, conversations and scratchpad in a `.ezharness` folder
inside it. Now each workspace has a folder in `~/.ezharness/projects/`, named after its
path, and the workspace keeps only your files.

You don't need to do anything. The first time ezharness starts in a workspace, it moves
that workspace's `.ezharness` folder there, with its jobs and reminders.

You should see no `.ezharness` folder in the workspace afterwards. `/help` names the new
folder.

If a file was in both places, the one in `~/.ezharness/projects/` stays, the other stays
where it was, and ezharness lists them each time it starts. Keep what you want of them,
then delete them.

To go back to an older version, put the folder back first. For a workspace at
`/home/you/code/my-app`:

```sh
mv ~/.ezharness/projects/-home-you-code-my-app ~/code/my-app/.ezharness
```

Jobs and reminders don't move back. Set them again in the older version.

## From 0.4 to 0.5: comments in .env

A ` #` in a `.env` value now starts a comment, as in other programs. If a password or another
value has a space and then `#` in it, put quotes around it:

```sh
EZHARNESS_MATRIX_PASSWORD="my #1 password"
```

## From 0.3 to 0.4: memory search and voice notes

If you use memory's search models, run their setup once more. It adds ONNX Runtime, so
ezharness runs the models itself.

```sh
python3 -B src/native_memory/setup.py ~/.ezharness --encoders-only
```

You should see `Preparing libonnxruntime.so`. Until you do this, search keeps using Python, as
before. Vectors you already have stay valid. After it, you can delete the Python environment in
`~/.ezharness/memory-models/venv`, unless you use the local learning model.

If you use the faster-whisper plugin for voice notes, get its new version to keep its model
loaded between notes. It comes with ezharness, so you add it again; you approve the new version
as before.

```sh
ezharness plugins add faster-whisper
```

## From 0.3: modes and sandbox settings

The modes are now auto, ask and plan. `unattended` is read as auto, in settings and in `!mode`.

Two kinds of settings aren't used any more. When ezharness starts, it says so if you still have them:

| You have | Do this |
|---|---|
| `EZHARNESS_MODE` or `EZHARNESS_TASK_LIMIT` | Remove them. Use `--mode`, `/mode`, or `!mode` to switch. The browser starts in Ask mode and has a **Mode** menu. |
| `EZHARNESS_SANDBOX_READ` or `EZHARNESS_SANDBOX_WRITE` | Put the folders in `EZHARNESS_SANDBOX` instead: the agent can read and change those ([how](environment.md#folders-sites-and-docker)). |

If you verified the bot's Matrix login with 0.2 or an early 0.3, verify it again
([steps](native-memory.md#use-it-on-your-phone)). That version could say "Verified" before the
server had the signature.

## From 0.2: conversations move into memory

Your conversations are taken over when you first list them. Nothing is deleted.

If the folder also served chats, ezharness can't tell which conversations were yours alone.
Those stay with their chat. With the gateway stopped, see which ones they are:

```sh
ezharness -C ~/my-workspace memory import
```

Then claim each one that's yours, by its ID:

```sh
ezharness -C ~/my-workspace memory import 20261210-031502-ab12
```

From then on, your terminal and your linked private chat know them.

## Go back to 1.0

1.0 can't read host jobs. While there is one, none of your jobs run there. A paused job runs again.

1. Send `!jobs` in your encrypted chat. Host jobs have `host:` in their line.
2. Cancel each one by its number, like `!jobs cancel 1`.
3. [Roll back](install.md#roll-back).

## Go back to 0.2

0.2 doesn't read memory. Export each conversation you want to go on with, into the folder 0.2
reads, then [roll back](install.md#roll-back):

```sh
ezharness -C ~/code/my-app memory export-legacy ID ~/code/my-app/.ezharness/sessions/ID.jsonl
```

**Not working?** [Check your setup](doctor.md) · [Messaging troubleshooting](messaging-troubleshooting.md)
