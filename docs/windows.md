# Use ezharness on Windows

ezharness runs on Windows 10 and 11. Commands run in PowerShell, or in Git Bash if there's no
PowerShell. Windows has no sandbox for them, so ezharness asks before more of what the agent
does. ezharness is newer on Windows than on Linux, and less tested.

## What you need

- [Rust](https://rustup.rs) 1.96 or newer. Its installer offers the Visual Studio build tools
  that Rust needs. Say yes.
- [Git for Windows](https://git-scm.com/download/win).
- An AI model and its key. [Where to get one](../README.md#3-connect-a-model)

## 1. Install it

Open PowerShell, then get ezharness and install it. This builds it, puts it in
`%LOCALAPPDATA%\Programs\ezharness`, and adds that folder to your PATH. The first build takes
a few minutes.

```powershell
git clone https://github.com/c4lyp5o/ezharness
cd ezharness
.\install.cmd
```

You should see `Installed ezharness 1.0.0 in …`. Then open a new PowerShell, so it finds
`ezharness`.

To update, run `git pull`, then `.\install.cmd` again. `.\install.cmd rollback` goes back to
the copy before.

## 2. Tell it about your model

Your settings go in `.ezharness\.env` in your user folder. This makes the folder and opens the
file.

```powershell
New-Item -ItemType Directory -Force $HOME\.ezharness
notepad $HOME\.ezharness\.env
```

Put in your endpoint, key and model, then save.

```
EZHARNESS_BASE_URL=https://api.example.com/v1
EZHARNESS_API_KEY=your-key
EZHARNESS_MODEL=your-model
```

## 3. Check it

This sends the model one small request.

```powershell
ezharness doctor --check-model
```

You should see `ok       model_connection    The provider returned a model reply.`

## 4. Start it

Give it the folder to work in.

```powershell
ezharness -C C:\Users\you\my-app
```

`ezharness web -C C:\Users\you\my-app` opens the [browser interface](browser.md) instead.

## What's different on Windows

| On Windows | What it means for you |
|---|---|
| No sandbox | In auto mode, a command that may change things asks you first, or the safety check answers. `/sandbox` says so. |
| PowerShell | Every command asks or goes to the safety check, even one that only reads. "Always allow" for a program isn't offered. |
| Git Bash | Used when there's no PowerShell. Commands that only read run without asking, as on Linux. |
| Plugins | Their tools, hooks and MCP servers run with all your rights, whatever access they ask for. They don't get your key or other settings from ezharness, but they can read your files. ezharness warns about this when it starts, when you approve a plugin, and in `/sandbox`. Only add plugins you trust. |
| Folder lists | `EZHARNESS_SANDBOX` separates folders with `;`, not `:`. |
| Local memory search models | Linux only. Text search works. |
| Messaging and voice | Tested on Linux only. |

## Not working?

| You see | Do this |
|---|---|
| ``linker `link.exe` not found`` while building | Install the Visual Studio build tools with "Desktop development with C++", then build again. |
| `ezharness needs Rust` or `needs Git for Windows` | Install what it names, open a new PowerShell, and run `.\install.cmd` again. |
| `can't replace …ezharness.exe` | ezharness is still running somewhere. Close it, then run `.\install.cmd` again. |
| `ezharness` isn't found after installing | Open a new PowerShell: the old one has the PATH from before. |
| `model_connection` isn't `ok` | Check the three lines in `.ezharness\.env`. See [Check your setup](doctor.md). |

How it works: [Confinement](../README.md#confinement).
