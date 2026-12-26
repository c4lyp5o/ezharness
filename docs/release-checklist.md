# Check a release before you ship it

Use this checklist with the same candidate binaries from the first local check through the phone test.

Record the candidate commit, installed binary versions and SHA-256 checksums,
Rust toolchain, Linux target, and connector protocol. Use the same binary pair
for each staged trial, upgrade and handset check. Record pass, fail or pending
for each item, with the log or transcript location.

## Build and local checks

- [ ] Run `cargo build --locked --release --workspace --bins`,
  `cargo test --locked --workspace` and `cargo clippy --locked --workspace --all-targets`.
  Run the suites on Linux with loopback sockets and the supported sandbox backends.
- [ ] Run `EZHARNESS_TEST_BIN=target/release/ezharness python3 -B -m unittest discover -s tests -v` and `python3 -B plugins/test.py`.
  Record the format-check result and any accepted lint or format baseline.
- [ ] Look for known security holes in the libraries: the repository's **Security** tab on GitHub, under
  **Dependabot**. Update a library that has one before you release.
- [ ] Run the README's [quick start](../README.md#quick-start) with an isolated profile and
  workspace. Confirm Doctor's text and JSON output, the first terminal task,
  and a resumed session.
- [ ] Do the same as a newcomer: a clean Ubuntu, only what the README says to install, each block pasted as printed.
  Also forget the key, and use a wrong one: the message has to say what to do.
- [ ] Open the candidate's [browser interface](browser.md) in a throwaway workspace
  and check the launcher, approvals, artifact preview, and shutdown.
- [ ] Confirm an OpenAI-compatible task and the native Anthropic tool-call round trip
  against the [local fixtures](../DEVELOPER.md#check-anthropic-requests).
- [ ] Record absolute binary sizes, dependency count, idle RSS, startup latency,
  model request overhead and research token usage against the last release.
  Record any accepted exceptions and the decision on the held-out comparison.

## Upgrade, rollback and disposable Matrix

- [ ] Stage in a temporary bin directory with `./install --bin-dir DIR --from-dir target/release`.
  Verify the core selects its paired connector. Upgrade over an earlier pair
  with existing settings, jobs and sessions, then roll back and read the
  earlier session again. Follow the [documented export procedure](upgrading.md#go-back-to-02)
  when testing a version that predates SQLite memory.
- [ ] Run `connectors/matrix/e2e/run.sh` with `E2E_RATE_LIMITS=synapse` and
  `E2E_BIN_DIR=target/release`. Include the standard, `progress`, `jobs`,
  `memory` and `voice` cases for capabilities in the release. The progress and
  jobs cases use local fixture endpoints. For provider-backed trials, agree on
  the endpoint and spend before running.
- [ ] Confirm encrypted replies and file delivery, typed approvals, and isolation
  after a room membership change. Check that `!stop`, graceful restart and a
  process crash update the original acknowledged card. Confirm manual
  continuation and no duplicate tool side effects.
- [ ] Confirm a private digest is delivered once, `!jobs history ID` survives
  restart, and `!jobs` displays the next occurrence with its offset. Exercise
  a missed slot and a failed or refused delivery.

## Owner's handset

- [ ] In a verified encrypted DM, send `!status`, complete a normal task, exercise
  a typed approval, send a PDF and receive a returned file.
- [ ] Confirm `!memory status` shows the verified link and expected scope. Recall
  a fact from the terminal in the chosen project and confirm another project
  keeps its own recall scope.
- [ ] If voice is supported on this setup, send a voice note and listen to the
  reply. Check stop or restart on the handset. Observe the first scheduled
  digest, its history entry, and no repeat delivery after restart.

## Release decision

- [ ] Record the supported Linux, connector, model and Matrix DM scope, optional
  dependencies, open issues and any waived gates. Update install, recovery and
  operator notes for the actual binary pair.
- [ ] Attach the signed phone app to the release, and check that [the phone guide](phone.md) names that file.
- [ ] Record owner acceptance before tagging and activating the release. Retain
  the rehearsed rollback pair and record its release ID.
