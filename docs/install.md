# Install, update, or roll back

One installer does all three. Run it from the ezharness folder, on Linux, as yourself, not root.

## 1. Check your computer

This lists what ezharness needs and what's missing. It only looks.

```sh
scripts/check.sh
```

You should see `Everything ezharness needs is here.` Under each missing item, it prints the
command that gets it on Ubuntu, Debian, Fedora or Arch.

| Section | What's in it |
|---|---|
| **Needed** | Linux, git, Python 3.10 or newer. |
| **Needed only to build it yourself** | Rust 1.96 or newer, and a C compiler. The download doesn't need them. |
| **Recommended** | bubblewrap, the sandbox that keeps the agent's commands in. |
| **Optional** | Node, uv, ffmpeg, GnuPG, Ghostscript, Tesseract, each for the features it names. |

### The sandbox

Commands that the agent runs are kept in by **bubblewrap**. Ubuntu 23.10 and newer don't let it
start, so there it needs a rule that comes with Ubuntu:

```sh
sudo apt install apparmor-profiles
sudo install -m 644 /usr/share/apparmor/extra-profiles/bwrap-userns-restrict /etc/apparmor.d/
sudo systemctl reload apparmor
```

Run `scripts/check.sh` again. You should see `ok` next to `bubblewrap, the sandbox`.

Without bubblewrap, ezharness uses **Landlock**, which is weaker: commands can't change other
files, but they can use any site without asking, and the tools of plugins don't work.

## 2. Install

Both ways put two programs in `~/.local/bin`: `ezharness`, and `ezharness-matrix` for the chat on your phone.
You should see `Installed` with the release's name, and `in /home/you/.local/bin`.

### Download it

This takes about a minute. It needs x86-64 or ARM64, and Ubuntu 22.04, Debian 12 or a newer system (glibc 2.35).

```sh
./install --download
```

It comes from the [releases page](https://github.com/c4lyp5o/ezharness/releases), and the installer checks it
against the release's `SHA256SUMS`.

To get a given version, name it: `./install --download 1.2.0`. A release's archive also holds
the installer: unpack it and run `./install` in that folder to install the programs in it.

### Or build it yourself

Get Rust from [rustup.rs](https://rustup.rs). The one from `apt` is too old. Open a new terminal after you
install it. Then run this in the ezharness folder. The first build takes ten minutes or longer.

```sh
./install
```

## 3. Check the commands

Open a new terminal, then:

```sh
ezharness --version
ezharness-matrix --version
```

If you see `command not found`, add `export PATH="$HOME/.local/bin:$PATH"` to your shell's
startup file (`~/.bashrc` or `~/.zshrc`), then open a new terminal.

Next, [connect a model](../README.md#3-connect-a-model). The installer never touches your
settings, chats or Matrix login. The installed `ezharness` also includes the
[optional browser interface](browser.md).

## Update

Get the new version, then install it the same way. If you build it yourself, leave out `--download`.

```sh
cd ~/ezharness
git pull
./install --download
```

You should see `Installed` with the active release ID. Save that line so you can
compare it if you roll back later.

A running gateway keeps the old programs until it restarts:
[update the gateway](messaging-runbook.md#update-or-roll-back-the-gateway). Coming from a much
older version? See [upgrading](upgrading.md).

## Try a build on the side

This installs into a folder of its own, and leaves your installed pair alone.

```sh
stage=$(mktemp -d)
./install --bin-dir "$stage/bin"
"$stage/bin/ezharness" --version
```

For a gateway trial, also give it a throwaway `EZHARNESS_HOME` and a workspace with `-C`.

## Roll back

This switches both programs back to the release before.

```sh
./install rollback
```

Use the same `--bin-dir` if you installed somewhere else. Chats, jobs, settings and the Matrix
login stay where they are. Going back to 1.0? [Cancel your host jobs
first](upgrading.md#go-back-to-10). A version from before memory doesn't see newer conversations,
unless you [export them first](upgrading.md#go-back-to-02).

You should see `Restored` with the previous release ID. Run
[Doctor](doctor.md), using the same bin directory, and check that **Release**
matches that ID.
Open ezharness in the original workspace and use `/resume` to reopen your saved
conversation. If a gateway is running, restart it to use the restored pair.

## When an install fails

| You see | Do this |
|---|---|
| `python3: No such file or directory` | Install Python: `sudo apt install python3` on Ubuntu and Debian. |
| `Some things ezharness needs are missing` | You're building it. Install what it lists as `missing`, or use `./install --download`. |
| `Can't get the release list` | Check your connection, and try again later. Or [build it yourself](#or-build-it-yourself). |
| `GLIBC_2.35' not found` | Your system is older than the download. [Build it yourself](#or-build-it-yourself). |
| `ezharness needs Rust 1.96 or newer` | Get it from [rustup.rs](https://rustup.rs), or run `rustup update`. Then open a new terminal. |
| `Missing executable` | The folder given to `--from-dir` needs both programs. Run `./install` to build both. |
| `No previous release is available` | There is nothing to go back to in that folder. Check `--bin-dir` if you used it. |
| `differs from the active release` | Someone replaced one of the installed files. Check it, or try the new pair with another `--bin-dir`. |
| `Another install or rollback is using` | A second install is running. Wait for it to finish, then try again. |

## How it works

Each install keeps a pair of programs in `~/.local/bin/.ezharness-install/releases/`. When both
are ready, one link switch makes them the active pair, so you never run one new program with
one old one. Older pairs stay on disk, so a rollback and a running gateway can still use them.

**Not working?** [Check your setup](doctor.md) · **Next:** [connect a model](../README.md#3-connect-a-model)
