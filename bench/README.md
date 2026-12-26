# Run the benchmarks

Start with the offline checks. Use the comparison section when you have chosen the models and agreed on the cost.

Run `bench/run.sh` from the checkout. It builds the debug CLI with the lockfile and
runs four synthetic tasks against a localhost endpoint. Pass `--binary` to select
an existing build, `--release` to measure a stripped build, and `--output` to name the report. It needs Python 3.10+, Rust,
and permission to listen on localhost. The fixtures use a fresh home and workspace.
The offline profile consumes no provider quota.

The smoke checks a Rust patch with a hidden assertion, a patch that compiles but fails
the project's own check at first (this one needs bubblewrap), a citation near the end of
a long saved page, a policy denial, usage on a retry, and history and usage after
resume. Its model replies are scripted. Use the live profile to measure task quality.

## Opt-in comparison

Supply provider credentials in `EZHARNESS_API_KEY` and `ANTHROPIC_API_KEY`. Use a
dedicated benchmark account or a provider-side spend limit for the ezharness endpoint.
The live profile needs a Claude Code CLI with `--bare` support and working bubblewrap
for grading Rust patches. Set both model IDs to pinned revisions and record any mapping
behind the OpenAI-compatible endpoint.

```sh
bench/run.sh --live --binary target/release/ezharness \
  --ez-model YOUR_PINNED_MODEL --ez-url YOUR_API_BASE_URL \
  --claude-model YOUR_PINNED_CLAUDE_MODEL --effort medium \
  --claude-budget 0.25 --trials 3 --timeout 90 --output /tmp/m1-live.json
```

Add `--ez-only` for an ezharness-only baseline. The runner reads `EZHARNESS_MODEL`
and `EZHARNESS_BASE_URL` when the corresponding flags are omitted. If your gateway
supports the Anthropic Messages API, pass its Claude-compatible root with
`--claude-url` and set `ANTHROPIC_API_KEY` for that endpoint.

The live suite runs 12 tasks per engine per trial. Each run has a timeout.
`--jobs N` runs trials concurrently and records the worker count. Compare latency
only between runs made at the same concurrency and under similar provider load.
The example sets a Claude Code budget of $0.25 per trial per task. ezharness
caps tool rounds and output per reply. Provider-side limits govern its dollar spend.
Both agents run without shell or web tools. Use disposable environments when running
other agents, and keep the same tool and provider settings across repeated comparisons.

Reports include first-attempt successes, results by task, all-trial consistency,
timings, usage coverage and grader findings. Cache and reasoning fields depend on
what the provider returns. Tool output bytes are estimates from retained session
messages. ezharness dollar cost is unknown without provider pricing. Compare configured
model and harness pairs if the endpoint and Claude Code cannot use the same model.

## Harder tasks, with shell

The live suite above has no shell and every task passes every trial, so it can't tell
harnesses apart. `bench/hard.py` has six Python tasks where both agents may run commands:
two bugs hiding behind one failing test, a rename with a deprecated alias, a cache built
from a spec, a speed-up that must keep behaviour on unsorted input, a CSV summary checked
on a file the agent never sees, and a crash traced across two nodes' logs. Hidden tests
run afterwards in bubblewrap, with no network.

```sh
python3 -B bench/hard.py --self-test     # references pass, starting states fail; no model
python3 -B bench/hard.py --ez-model MODEL --claude-model MODEL --trials 3 --jobs 3 --output ~/hard.json
```

ezharness runs in auto mode through `EZHARNESS_BASE_URL`. Claude Code runs in its own auto
mode with your own login, without user settings, MCP servers or skills, inside bubblewrap
that only lets it write its workspace and its own state. Use the same model on both sides.

## Skills

`bench/skill_eval.py` checks whether a skill helps, and whether one the agent wrote for itself
in a look back helps or hurts. It has three task families. Each has a task A and a task B in
another project that share a house procedure. Task B runs three ways, each in a fresh home:

| Arm | Skills when task B runs |
|---|---|
| `none` | none |
| `seeded` | one written by hand that describes the procedure |
| `learned` | what the look back saved after task A, copied to a home with no memory of A |

It records pass or fail, seconds, tool calls, failed tool calls and tokens.

Check the graders first. This needs no model and costs nothing.

```sh
python3 -B bench/skill_eval.py --self-test
```

See how many agent sessions a run makes. The default, three trials, makes 36.

```sh
python3 -B bench/skill_eval.py --plan
```

Then build a release and run it. This calls your model through `EZHARNESS_BASE_URL` and
`EZHARNESS_API_KEY`, and spends tokens.

```sh
cargo build --locked --release
python3 -B bench/skill_eval.py --ez-model YOUR_MODEL --trials 3 --check --output ~/skill-eval.json
```

With `--check`, it exits 1 if learned skills pass fewer B tasks than no skill, or use more than
20% more tokens (`--margin`).

## Memory

These run in fresh homes and need no provider:

```sh
python3 -B bench/memory_recovery.py --binary target/debug/ezharness     # kills, full disks, crowds
python3 -B bench/memory_continuity.py --binary target/debug/ezharness   # phone to terminal and back
python3 -B bench/memory_eval.py --binary target/debug/ezharness --output /tmp/memory.json
```

`memory_recovery.py --old PATH` also opens exported conversations with an older ezharness.
`memory_eval.py` asks 104 questions about 13 small projects. `--crowded` puts them in one busy
project, which is much harder. `--models DIR` adds the search models. `--chat --answers` learns
and answers with the model in `EZHARNESS_MODEL`, `EZHARNESS_BASE_URL` and `EZHARNESS_API_KEY`,
which takes about half an hour.

For a real Matrix server in Docker, with your model: `E2E_CASE=memory connectors/matrix/e2e/run.sh`.

### LongMemEval

The public benchmark: 500 questions, each with about 48 earlier conversations. Get the cleaned
version (MIT) from [Hugging Face](https://huggingface.co/datasets/xiaowu0162/longmemeval-cleaned),
then:

```sh
python3 -B bench/longmemeval.py --data longmemeval_s_cleaned.json --binary target/release/ezharness \
  --models ~/.ezharness/memory-models --output ~/lme/run.jsonl
```

It scores what recall finds, not answers: whether the conversations and messages that hold the
answer are among the items the agent sees.
Without `--models` it's words only and takes minutes. With them, the first run takes about 7 hours
on a 4-core i5, plus an hour and a half for the vectors of the user's sentences. The vectors are
kept in a cache next to the output. After that a
run takes about 15 minutes, or 45 with `reranked` among the `--modes`. A run that stops goes on from
where it was. `--limit N` takes about N questions, the same share of each type. `--ranked` keeps
everything recall found, best first, to try other cuts without running it again. The summary goes
to `run.summary.json`.

To grade answers as well, it needs a chat model: set `EZHARNESS_BASE_URL` and `EZHARNESS_API_KEY`
in the environment you run it from. The benchmark's own prompts answer and grade, one for each
question type and one for questions that can't be answered.

- `--answer MODEL` answers from what recall showed, as if that were the whole history.
- `--agent MODEL` asks ezharness itself, in print mode, as of the day the question was asked
  (`EZHARNESS_TODAY`). It gets recall before the question and can search with its own tools.
- `--max-tokens N` stops before a run spends more than N tokens on answers.
- `--learn MODEL` first runs every exchange through the chat learner, which is about 250 model
  calls a question. `--keep DIR` saves each question's memory, so `--from DIR` can measure
  another build on the same learned facts without learning again.
- `--jobs N` runs N questions at once.
- `--plugin DIR` also gives each history to that [memory plugin](../docs/plugins-runbook.md#memory-from-a-plugin),
  such as `plugins/hindsight` or `tests/notebook`, and asks it too. Passing it says yes to it: the
  script enables it in each throwaway home. `plugin` scores its notes alone, by the messages they
  cite, and `MODE+plugin` what the agent sees with them; `--answer` answers from that. Its settings
  come from the environment (`EZHARNESS_PLUGIN_<NAME>__…`), and it needs bubblewrap: where that
  can't use `/tmp`, set `TMPDIR` to a folder that it can.

A reasoning model may answer nothing within the benchmark's small limits, since its reasoning
counts toward them. So answers get up to 16,000 tokens, or 32,000 when that runs out, and grades
2,000.

## Resource measurements and local replay

The scorecard counts distinct transitive normal and build packages for binaries it builds.
It measures the core gateway RSS on Linux after a disposable protocol fixture reports
ready. The live profile measures first-request input for `Reply OK.` in an empty
workspace with default tools, with no plugins, with ten sample skill
plugins, and with ten sample tool plugins. Use `--resources-only` to run the probes without the task suite.

Pass `--replay-session PATH` to estimate the effect of a 4,000- or 6,000-character
tool-result cap on a saved research session. Set `--replay-fixed-tokens N` to the
measured empty-workspace overhead. The replay reads the trace locally and writes only
aggregate counts. Its estimates use cumulative message bytes calibrated to the original
reported input. They do not measure cache costs or whether a capped run would still
answer correctly.

## Live web citation probe

With the endpoint variables set, run `python3 bench/web_probe.py --binary target/debug/ezharness`.
It serves a synthetic page on localhost and checks that the model follows the web
excerpt to the saved page and cites a revision beyond the excerpt. It prints only
the result, tool sequence, byte counts and token usage.
