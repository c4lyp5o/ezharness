# AGENTS.md

Instructions for AI agents, and new maintainers, working on this repository.

## What this is

ezharness is an agent harness in Rust. It has a terminal app (ratatui), print mode (`-p`),
a local browser interface (`ezharness web`), and an end-to-end encrypted Matrix gateway with a
separate connector (`connectors/matrix/`). The agent works in one folder, behind a path jail
and a sandbox (bubblewrap, or Landlock), with three modes: auto, ask and plan. Conversations
are remembered in one SQLite file.

## First hour

1. Read [README.md](README.md) for what it does, then [DEVELOPER.md](DEVELOPER.md) for the
   commands, the tests and the source map.
2. Run the checks in DEVELOPER.md § Test before you change anything, so you know the baseline.
3. How a release is checked is in the [release checklist](docs/release-checklist.md).

## Hard rules

1. **No commits, pushes, tags, releases or deploys without the owner's explicit OK.** Patch, test, report.
2. **Never print, log or commit secrets.** No keys, passwords or tokens in code, fixtures, logs
   or commit messages. `.env` files and `connectors/matrix/` state stay out of Git.
3. **Never report a check as passing unless you ran it.** Quote the real numbers. A skipped
   check is not a pass.
4. **Tests never touch real data.** Use a throwaway `EZHARNESS_HOME` and workspace, and a local
   test model. Never point a test at someone's running gateway.
5. **Prove a regression test catches the bug.** Undo the fix, watch the test fail, restore it.
6. **Don't weaken the walls.** A new tool that takes a path goes through `resolve` in
   `src/tools/gate.rs`. Anything that runs a program goes through the sandbox. Every approval goes
   through `tools::ask`. There are two exceptions. One is an owner-approved host job (`!jobs host`,
   docs/messaging-runbook.md § Host jobs): the owner approves it by chat command in their
   verified encrypted DM, never the agent, and it runs the digest-pinned script outside the sandbox.
   Don't add another way to create one. The other is `host_admin` (`src/tools/host.rs`): it starts, stops or
   restarts one existing service or container, after the owner approves it once or for the session. What uses
   files the agent can change, or could lock the owner out (`lifeline`), asks every time.
7. **The safety check never says yes to an attack.** After changing `src/checker.rs` or its
   prompt, run `the_model_decides_well` (DEVELOPER.md § With a real model) a few times.

## Branches and commits

- `development` is where work goes; `master` is released code, and only `development` merges into it.
- Commit subjects are one plain sentence in the imperative. The body says why.
- User-visible changes get a line under `[Unreleased]` in [CHANGELOG.md](CHANGELOG.md).

## Conventions

- Rust, edition and toolchain as in `Cargo.toml` (Rust 1.96 or newer). `cargo clippy` stays
  free of warnings; an `allow` carries a comment with its reason.
- Minimal, task-scoped diffs. Don't reformat code you didn't change.
- Comments say why, not what.
- Tests sit next to the code they test. Python checks live in `tests/`, `plugins/test.py` and `bench/`.
- Nothing may need an AI model of its own to work: models are optional extras.

## Invariants

- **Conversations** (`src/conv.rs`, `src/journal.rs`): the terminal, `-p`, the browser and the
  gateway share one lifecycle. The journal saves around every tool call. An interrupted turn waits for the
  user to continue, and an uncertain command asks again.
- **Memory** (`src/native_memory/`): a conversation belongs to the owner or to one room, and
  every query filters by that. What comes up by itself is the user's own words, with a
  reference. Learning only learns from what the user said.
- **Gateway** (`src/gateway/`): one workspace per gateway, one chat turn at a time, and a scheduled job may run alongside it. The connector
  only accepts verified devices, and posts private things only to a chat with just the owner and the bot.
  What a program hands in (`ezharness tell`, `src/gateway/told.rs`) is shown to the owner first, and is never their word.
- **Plugins** (`src/plugins.rs`): approval is per hash, and the approved copy is what runs.
  `BUILT_IN` lists every folder in `plugins/`; a test checks.
- **Connector protocol** ([docs/connectors.md](docs/connectors.md)): additions are optional,
  with safe defaults, so older connectors keep working.

## Writing docs

User docs are easy, straightforward and for everyone.

- **Structure**: one page or section, one job, titled with the task ("Turn on messaging").
  What you need, then numbered steps that start with a verb, then what success looks like
  ("You should see …"), then links for "Not working?" and "How it works". Troubleshooting is a
  table: *you see* / *do this*.
- **Tone**: talk to "you" in plain words. Explain a term the first time. Say what a step costs
  or changes. State a warning as a fact with its reason, right where it matters. No hype,
  jokes or apologies.
- **Cadence**: short sentences, one idea each; paragraphs of one to three lines. Say what a
  block does, then show the block. Each block is one action that pastes whole, with no
  comments inside.
- **Scope**: describe the current version only. Reasons, limits and measurements go in the
  runbooks; upgrade steps in [docs/upgrading.md](docs/upgrading.md).
- **Examples** use neutral names (`acme`, `my-app`, `example.com`, `/home/you`), never anyone's
  real setup.
- **Before it ships**: run every command as printed; match the app's words exactly; check that
  links resolve.

## Docs hygiene

- Cite code as a file plus the symbol (`src/tools.rs` `resolve`), not a line number.
- README is the front door, CHANGELOG the history, DEVELOPER.md the workflow, and
  [docs/environment.md](docs/environment.md) every setting. A new setting goes in
  `docs/environment.md`, `env.example` and `config.example.toml` together.
