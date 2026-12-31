# Use ezharness on Windows

ezharness runs on Windows 10 and 11. Commands run in PowerShell, or in Git Bash if there's no
PowerShell. Windows has no sandbox for them, so ezharness asks before more of what the agent
does. ezharness is newer on Windows than on Linux, and less tested.

## What you need

- A PC with an Intel or AMD processor. ezharness isn't tested on ARM PCs.
- An AI model and its key. [Where to get one](../README.md#3-connect-a-model)

## 1. Install it

Open PowerShell. This downloads ezharness into your Downloads folder and unpacks it.

```powershell
cd $HOME\Downloads
curl.exe -fLO https://github.com/c4lyp5o/ezharness/releases/download/v1.2.0/ezharness_v1.2.0_windows_x86_64.zip
Expand-Archive ezharness_v1.2.0_windows_x86_64.zip .
```

Then install it. This puts it in `%LOCALAPPDATA%\Programs\ezharness`, and adds that folder to your PATH.

```powershell
.\ezharness_v1.2.0_windows_x86_64\install.cmd
```

You should see `Installed ezharness 1.2.0 in …`. Then open a new PowerShell, so it finds
`ezharness`.

To update, do the same with the newest zip from the
[releases page](https://github.com/c4lyp5o/ezharness/releases). To go back to the copy before, run
`install.cmd rollback` in the same way.

**Did you download the zip with your web browser?** Windows may then warn about an unknown publisher,
because the programs aren't signed. To check your zip first, run `Get-FileHash` on it, and compare the
result with its line in the release's `SHA256SUMS`. If they match, choose **More info**, then **Run anyway**.

### Or build it yourself

Get [Rust](https://rustup.rs) 1.96 or newer, and [Git for Windows](https://git-scm.com/download/win).
Rust's installer offers the Visual Studio build tools that it needs. Say yes. Then open a new
PowerShell. The first build takes a few minutes.

```powershell
git clone https://github.com/c4lyp5o/ezharness
cd ezharness
.\install.cmd
```

To update, run `git pull`, then `.\install.cmd` again.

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
| No server check | The tools that [check and restart services](auto-mode.md#check-your-linux-server) are only on Linux. Commands like `docker compose up` ask you each time, as on Linux. |
| PowerShell | Every command asks or goes to the safety check, even one that only reads. "Always allow" for a program isn't offered. |
| Git Bash | Used when there's no PowerShell. Commands that only read run without asking, as on Linux. |
| Plugins | Their tools, hooks and MCP servers run with all your rights, whatever access they ask for. They don't get your key or other settings from ezharness, but they can read your files. ezharness warns about this when it starts, when you approve a plugin, and in `/sandbox`. Only add plugins you trust. |
| Folder lists | `EZHARNESS_SANDBOX` separates folders with `;`, not `:`. |
| Local memory search models | Linux only. Text search works. |
| Messaging and voice | Tested on Linux only. |
| Plugins from a Git address | They need [Git for Windows](https://git-scm.com/download/win). |

## Not working?

| You see | Do this |
|---|---|
| ``linker `link.exe` not found`` while building | Install the Visual Studio build tools with "Desktop development with C++", then build again. |
| `ezharness needs Rust` or `needs Git for Windows` | Install what it names, open a new PowerShell, and run `.\install.cmd` again. |
| `install.ps1 is missing` or `Unpack the whole zip` | Unpack the whole zip into a folder, then run the `install.cmd` in that folder. |
| `can't replace …ezharness.exe` | ezharness is still running somewhere. Close it, then run `.\install.cmd` again. |
| `ezharness` isn't found after installing | Open a new PowerShell: the old one has the PATH from before. |
| `model_connection` isn't `ok` | Check the three lines in `.ezharness\.env`. See [Check your setup](doctor.md). |

How it works: [Confinement](../README.md#confinement).
