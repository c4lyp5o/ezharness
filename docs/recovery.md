# Back up and restore

Keep an encrypted copy of your agent somewhere else, so that you can get it back if this computer breaks.

## Turn on backups

You need a place that isn't on this computer's disk, like a network drive or a USB drive that stays in.
From the ezharness folder, in a terminal:

```sh
./backup setup /mnt/my-drive/ezharness-backups
```

It asks you to choose a password. **Put it in your password manager:** nobody can open the backups
without it, not even you. Then it makes the first one, and one every night at 3:30.

| What | |
|---|---|
| **In a backup** | chats, memory, who your agent is (`SOUL.md`) and who you are (`USER.md`), reminders, jobs, settings with your keys, plugins with what they saved, and skills |
| **Not in it** | the files in your workspace, the agent's scratch files with what you sent it in chat, the browser's logins, the phone's connection, the bot's Matrix login, the voice apps, and the memory's search models |
| **Kept** | one a day for 7 days, and one a week for 4 weeks |

- **Is it working?** `ezharness -C YOUR-WORKSPACE doctor` warns you when the last one is more than two days old.
- **Make one now:** `./backup run`. After it's written, it's read back to check that it opens.
- **Turn it off:** `./backup off`. The backups you have stay.
- The password is also in `~/.ezharness/backup/`, where only you can read it.

**Your workspace isn't in the backup,** also when it's in `~/.ezharness/workspace`. Keep your projects in git and push
them, and copy other files you need somewhere else.

**Don't just copy `~/.ezharness`.** The Matrix login in an old copy is out of date: the bot then does
old messages again, and doesn't answer new ones.

## My computer died

On the new one, use **the same user name** as before.

1. **Install ezharness.** [What you need first](install.md#1-check-your-computer), then:

   ```sh
   git clone YOUR-COPY-OF-EZHARNESS && cd ezharness && ./install
   export PATH="$HOME/.local/bin:$PATH"
   ```

2. **Restore the newest backup.** It asks for the password.

   ```sh
   ./backup restore /mnt/my-drive/ezharness-backups/ezharness-20261212-033000.tar.gz.gpg
   ```

3. **Log the bot in again,** with its password. It becomes a new device.

   ```sh
   ezharness-matrix login --homeserver matrix.example.org --user ez
   ```

4. **Compare emojis with your phone.** Your Matrix app may first say that the bot's identity changed,
   which is right this time. Until you've done this, the bot doesn't use its memory.

   ```sh
   ezharness-matrix verify @you:matrix.example.org
   ```

5. **Start it,** and keep it running:

   ```sh
   systemctl --user daemon-reload
   systemctl --user enable --now ezharness-gateway
   loginctl enable-linger "$USER"
   ```

6. **Check:** `ezharness -C ~/.ezharness/workspace doctor`, and say hello in your old chat with the bot.
7. **Set up again, if you had them:** [backups](#turn-on-backups), [voice](voice.md), and
   [the memory's search models](native-memory.md#make-it-smarter). Give voice the same folders as before.
8. In your Matrix app, remove the bot's old device if you can, or log it out from the bot's account.

What you said after the last backup is gone.

## A bad update

`./install rollback` goes back to the version before. [Steps](messaging-runbook.md#update-or-roll-back-the-gateway)

If you went back too far, go to any version you had. They're all kept:

```sh
ls ~/.local/bin/.ezharness-install/releases
./install --from-dir ~/.local/bin/.ezharness-install/releases/0.3.0-0.1.0-EXAMPLE
```

## If something fails

- **`Is the drive on and connected?`** The drive isn't mounted. Nothing was written. Connect it, then `./backup run`.
- **`the password is wrong`** It's the one from when that backup was made.
- **`has something in it, and it would be lost`** This computer already has an ezharness. Stop the bot, and move `~/.ezharness` away.
- **`Use the same user name`** Memory and reminders belong to the workspace's full path, which has your user name in it.
- **What happened at night?** `journalctl --user -u ezharness-backup`

**How it works:** [the backup script](../backup) · **Every setting:** [environment.md](environment.md)
