# Develop ezharness

How to build it, test it, and make a release. To use ezharness, start with the [README](README.md).

## What you need

Rust, a C compiler, git and Python, plus Docker for the Matrix tests.

```sh
scripts/check.sh --build
```

## Build

This builds both programs, `ezharness` and the Matrix connector `ezharness-matrix`, with the
locked dependencies.

```sh
cargo build --locked --release --workspace --bins
```

To try that build without touching your installed one, stage it in another folder
([install guide](docs/install.md)). To install it, use `./install --from-dir target/release`.

## Test

These are the checks to run before every commit.

```sh
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets
python3 -B plugins/test.py
python3 -B tests/test_install.py
python3 -B tests/test_backup.py
```

You should see every test pass, and clippy with no warnings.

The sandbox tests run real commands under bubblewrap and Landlock, and skip a backend that
isn't available. Bubblewrap mounts its own `/tmp`, so tests whose workspace is under `/tmp`
skip the bubblewrap cases. To run them, point `TMPDIR` at a folder outside `/tmp`:

```sh
mkdir -p ~/.cache/ezharness-tests
TMPDIR=~/.cache/ezharness-tests cargo test --locked --workspace
```

### With the local browser server

Build the binary and run the HTTP integration check with a throwaway workspace and model.

```sh
cargo build --locked --bin ezharness
python3 -B tests/test_web.py
```

### Change the browser's look

The page's stylesheet is built with Tailwind from `web/input.css`. The output,
`src/web_ui/style.css`, is committed, so building ezharness needs no Node. Animations use
the browser's own `element.animate`. After changing `web/input.css` or the classes in
`src/web_ui/index.html` or `app.js`, rebuild the stylesheet. This needs Node and
downloads the tools the first time:

```sh
sh web/build.sh
```

### The Android app

You need JDK 17 or newer, Gradle 8.13 or newer, and the Android SDK with platform 36 and build tools 36.0.0.
Point `ANDROID_HOME` at the SDK.

```sh
cd android && gradle testReleaseUnitTest lintRelease assembleRelease
```

The APK is in `android/app/build/outputs/apk/release/`. Phones only install a signed one: put `storeFile`,
`storePassword`, `keyAlias` and `keyPassword` in `android/keystore.properties`, which Git ignores.

`plugins/test.py` tests the other end against a pretend phone. Pairing's proof is checked with the same
numbers on both sides, in `test_pairing` and `GuardTest.kt`.

Test the questions and Stop on an emulator with its own touchscreen. `adb shell input tap` skips the
step where Android marks touches, so it works even when a finger doesn't:

```sh
adb emu event mouse 540 1780 0 1 && adb emu event mouse 540 1780 0 0
```

### The browser plugin

`plugins/test.py` drives a real Chromium against pretend sites. Without one, it skips those tests. Get one once:

```sh
EZHARNESS_HOME=~/.cache/ezharness-test python3 plugins/browser/browser.py setup
EZHARNESS_TEST_BROWSER=~/.cache/ezharness-test python3 -B plugins/test.py
```

### Check Anthropic requests

The workspace suite includes a local Anthropic fixture. Run it on its own to
check the Messages API request, streamed tool calls, and compaction.

```sh
cargo test --locked --bin ezharness anthropic_round_trips_tool_calls_and_reads_plain_replies
```

### With a real model

The safety check's test asks your configured model about 80 short questions. Run it after
changing the safety check's prompt or rules. No case that should be a no may ever be a yes.

```sh
set -a; . ~/.ezharness/.env; set +a
cargo test --locked --bin ezharness the_model_decides_well -- --ignored --nocapture
```

### On a real Matrix server

These start a throwaway Synapse server in Docker, with its own users and home. `progress` and
`jobs` use a local test model; the standard suite and `memory` use your configured model.

```sh
E2E_CASE=progress E2E_RATE_LIMITS=synapse connectors/matrix/e2e/run.sh
E2E_CASE=jobs E2E_RATE_LIMITS=synapse connectors/matrix/e2e/run.sh
E2E_RATE_LIMITS=synapse connectors/matrix/e2e/run.sh
```

`E2E_BIN_DIR` tests a staged pair instead of a fresh build. `E2E_PORT` runs two at once.
The voice case needs FFmpeg and a speech app: see the comments at the top of
`connectors/matrix/e2e/run.sh`.

### Benchmarks

The [benchmark guide](bench/README.md) covers the offline smoke checks, the comparison with
Claude Code, and memory on LongMemEval. Runs with a model cost tokens.

## Branches and releases

- `development` is where work goes. Branch from it (`fix/…`, `feat/…`, `chore/…`).
- `master` is released code. Only `development` merges into it.
- Commit subjects are one plain sentence in the imperative: "Ask before commands use new sites".
  The body says why.
- User-visible changes get a line under `[Unreleased]` in [CHANGELOG.md](CHANGELOG.md).

A release, only with the owner's OK:

1. Run every check above, and the [release checklist](docs/release-checklist.md).
2. Set `version` in `Cargo.toml`. Change the connector's version in
   `connectors/matrix/Cargo.toml` only if the connector changed.
3. In `CHANGELOG.md`, move `[Unreleased]` under `## [x.y.z] - YYYY-MM-DD`.
   Put the new version in the download names in `docs/windows.md` and `docs/phone.md`.
4. Merge `development` into `master` and push it. To try the builds first, run
   `gh workflow run publish.yml --ref master`: it publishes nothing. Then tag it `vx.y.z`.
5. Push the tag. GitHub Actions (`.github/workflows/publish.yml`) runs the checks,
   builds both programs for Linux on x86-64 and ARM64 and for Windows on x86-64, and publishes the release with its
   `CHANGELOG.md` section and `SHA256SUMS`. A tag that doesn't match `Cargo.toml` stops it.
6. Add the phone app, built from the same tag and signed with the release key. Then try the README's quick start on a
   clean computer.

   ```sh
   gh release upload vx.y.z ezharness-x.y.z.apk
   ```

Every push to `development` or `master`, and every pull request, runs the same checks
(`.github/workflows/test.yml`), and the Rust tests on Windows too.

## Report a security problem

Don't open a public issue for it. On GitHub, open the repository's **Security** tab and choose **Report a vulnerability**.
Only the maintainers see it. Say what an attacker can do, and how to reproduce it.

## Source map

| Path | What's in it |
|---|---|
| `src/llm.rs`, `src/llm/` | the agent loop: streaming, retries, context, budget and usage |
| `src/tools.rs` | the tools |
| `src/tools/gate.rs` | the walls: the approval gate, `ask`, and `resolve` for paths |
| `src/tools/host.rs`, `src/tools/host/filter.rs` | checking and restarting services and containers, and what's left out of their logs |
| `src/checker.rs` | the safety check of auto mode |
| `src/prompt.rs` | the system prompt |
| `src/conv.rs` | one conversation's lifecycle, shared by the TUI, `-p` and the gateway |
| `src/journal.rs` | saving each step of a turn, and what to do when one was cut off |
| `src/verify.rs` | the project's check: finding it, running it, having the agent fix what fails |
| `src/sandbox.rs`, `src/wall.rs` | the jail, bubblewrap and Landlock; what commands can reach online |
| `src/shell.rs` | the process runner and command classifier |
| `src/config.rs`, `src/config/` | settings: the environment, `.env` files, `config.toml` |
| `src/native_memory/` | remembered conversations: storage, search, learning, forgetting |
| `src/memory.rs`, `skills.rs`, `session.rs`, `soul.rs` | notes, skills, sessions, the persona |
| `src/plugins.rs`, `src/hooks.rs`, `src/mcp.rs`, `src/commands.rs` | plugins, their hooks, MCP servers, your own commands |
| `src/providers.rs` | memory plugins |
| `src/pictures.rs` | pictures for the model, without where they were taken |
| `src/voice.rs` | `ezharness voice`: choosing apps for voice notes and replies |
| `src/tell.rs`, `src/gateway/told.rs` | `ezharness send` and `ezharness tell`: the command, and the gateway's side |
| `src/jobs.rs`, `src/reminders.rs` | scheduled jobs and reminders |
| `src/doctor.rs` | `ezharness doctor` |
| `src/gateway/` | `ezharness gateway`: chats, approvals, commands, voice, jobs, the connector protocol |
| `src/ui/` | the terminal app |
| `src/web_ui.rs`, `src/web_ui/` | the opt-in browser interface |
| `web/` | builds the browser's stylesheet and Motion bundle |
| `connectors/matrix/` | `ezharness-matrix`: login, verification, the encrypted Matrix bridge |
| `plugins/` | the plugins built into ezharness |
| `android/` | the app for the `phone` plugin: `PhoneService.kt` (eyes and hands), `Guard.kt` (what's off limits), `Link.kt` (pairing and connection), `Overlay.kt` (questions and Stop), `ui/` |
| `install`, `scripts/check.sh` | the installer, and what it checks first |
| `bench/` | benchmarks |
| `migrate/` | importing conversations from another agent |

## How the safety check is built

`src/checker.rs`, with its tests in `src/checker/tests.rs`. Every approval goes through `tools::ask`, which takes a `Deed`. In auto mode for the owner (`Controls::unattended()`), `checker::decide` answers. An approved plan counts as the owner's words for it.

- **Code first, then the model.** `outside()` sorts a command into `Check` (the model decides), `Allowed` (only with the owner's words, and the code looks for the model's quote in what they typed), `Plainly` (do it another way) or `Never`. Only what a person could read at a glance gets that far: `plain()` refuses anything where bash and this code could see something else.
- **The owner's words** are the saved messages with `"typed": true`. Only front-ends set that, through `ctl.original_text`. Never let anything that the agent read get there. Voice notes also have `"spoken": true`, and can't allow anything.
- **`files_that_it_pushes` is a guard against mistakes, not a lock.** It goes by the project's own record of what was pushed, in `.git`, which the agent can change. And any code that's pushed runs in CI anyway.
- **An answer counts for the same command, rule and facts.** A file can change between two identical commands.
- **After changing `SYSTEM` or the rules,** run the real-model test a few times. One run costs about 80 short requests. No case that should be a no may ever be a yes. [The command](#with-a-real-model)

## Maintainer notes

How a release is checked. You don't need this to use ezharness.

| Document | Contents |
|---|---|
| [docs/release-checklist.md](docs/release-checklist.md) | Checks before a release ships |
