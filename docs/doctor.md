# Check your setup

Doctor tells you what is ready without changing your setup. You can run it while
the gateway is running.

You need ezharness installed ([quick start](../README.md#quick-start)).

## 1. Run Doctor

Run it for the folder you want the agent to work in.

```sh
ezharness -C ~/code/my-app doctor
```

You should see the folders it uses, then one line per check:

```
ok       workspace           Project folder resolved.
ok       model               Model name configured.
ok       sandbox             Bubblewrap. Commands ask before they use a new site.
warning  matrix_login        For Matrix use, run ezharness-matrix login.
optional voice               Off. Choose an app with ezharness voice.
```

A build installed with `./install` on Linux also shows **Release** above the checks. Compare
that ID with the installer's `Installed` or `Restored` line to confirm which
build you ran, even when two builds have the same version.

## 2. Read the result

| It says | It means |
|---|---|
| `ok` | Ready. |
| `warning` | Something is missing for a feature you may use. The line says what to do. Matrix warnings apply when you use the Matrix gateway. |
| `optional` | An extra that's off, like voice or backups. Turn it on only if you want it. |
| `error` | ezharness can't work like this. Fix it first. |

Doctor ends with exit code `0` when nothing blocks you, and `2` when there's an error: the
folder is invalid, the settings can't be read, the model ID is missing, a requested sandbox can't start,
or the optional model check fails.

## 3. Share it, if you ask for help

This prints the same report as JSON, without your paths, model, endpoint, Matrix IDs or keys.

```sh
ezharness -C ~/code/my-app doctor --json
```

## 4. Check the model connection

Run this when you want Doctor to send one short request to your configured provider.
The request can use a small amount of your model quota.

```sh
ezharness -C ~/code/my-app doctor --check-model
```

You should see `ok` beside `model_connection`. When the endpoint is an ezllm
gateway, `ezllm` says so, and warns if ezllm doesn't list your model for the key.
A failed check reports an error and
exit code `2`. Use `--json` with `--check-model` if you need a machine-readable
result. The report leaves out the provider reply, endpoint, model ID, and key.

## What Doctor checks by default

Plain `doctor` checks the local configuration. Use `--check-model` to check
whether the provider returns a model reply. To check the Matrix connection,
[send a message to the bot](messaging.md). See [Model settings](environment.md#model)
if the request fails. To try the local server, follow the [browser guide](browser.md).

**Not working?** [Install troubleshooting](install.md#when-an-install-fails) ·
[Messaging troubleshooting](messaging-troubleshooting.md) · **How it works:** [settings](environment.md)
