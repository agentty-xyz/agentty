# Live benchmark

This manual benchmark runs real sessions through
[`agentty run`](../../../../docs/site/content/docs/usage/headless-runs.md) on every
configured harness provider and agent CLI, so it exercises the prompts, answer schema,
tools, worktree, commit, and focused review that interactive sessions use. Running one
task on a harness provider and on an agent CLI with the same model separates the cost of
Agentty's prompts from the cost of the harness. It makes live model calls and never runs
in CI: the `live_benchmark` target is left out of `--tests`, and Clippy only compiles
it.

## Cases

Each case runs in a scratch, single-commit clone of this repository at the selected
revision, with its own Agentty root. The clone has no remote; its `origin/main` ref
names that revision, so the repository's checks have a base to compare a session's work
with. The project's fast, review, and smart agents are set to the backend and model
under test, so every model call of a run goes to one provider.

| Case              | Task                                                                      | Passes when                                                                                                             |
| ----------------- | ------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| `code_search`     | Find where a finished Harness turn fails because the base branch moved.   | Exit 0, no changed files, and the answer names `base_branch.rs` and `verify`.                                           |
| `design_question` | Propose ways to cap a session's model spending, then ask which to pursue. | Exit 5 with `--answer-questions fail`, no changed files, and a question with two or more options.                       |
| `edit_and_test`   | Add `ReasoningLevel::is_at_least` to `ag-contracts` with a unit test.     | Exit 0, both files contain the method, and `cargo test -p ag-contracts --lib reasoning` passes in the session worktree. |
| `turn_trace`      | Name six items a Harness turn passes through, from worker to provider.    | Exit 0, no changed files, and the answer holds each item's name and file path; `detail` lists the missing ones.         |

The `code_search` check names the current location of that failure; update it when the
code moves.

`turn_trace` is the search-heavy case: the items are declared in five crates, the trace
also passes through `ag-runtime`, and each item is found from the one before it. A file
path matches when the answer contains it relative to the repository, so an absolute path
passes too. Before scoring an answer, the check looks for each item's declaration in the
clone, and fails every run with `the case is stale` and the missing declarations when
the revision has renamed or moved one. The `live_benchmark_case` test target runs the
same check on the current checkout without a model, so CI fails when a change makes the
case stale; update `TURN_TRACE_ITEMS` in `case.rs` then.

## Providers

A harness provider runs only when its credentials are set. An agent CLI runs only when
`AGENTTY_BENCHMARK_PROVIDER` names it, because it spends that CLI's own subscription.
Others print `SKIP` with the reason.

| Provider            | Backend  | Requires                                                   | Default model                      |
| ------------------- | -------- | ---------------------------------------------------------- | ---------------------------------- |
| `anthropic`         | harness  | `ANTHROPIC_API_KEY`                                        | `claude-sonnet-5-5`                |
| `openai`            | harness  | `OPENAI_API_KEY`                                           | `gpt-6.1-sol`                      |
| `chatgpt`           | harness  | `CHATGPT_AUTH_FILE`, or `ag-harness login chatgpt` sign-in | `chatgpt/gpt-6.1-sol`              |
| `muse`              | harness  | `MODEL_API_KEY`                                            | `muse-spark-1.3`                   |
| `kimi`              | harness  | `KIMI_API_KEY`                                             | `kimi-k3`                          |
| `qwen`              | harness  | `DASHSCOPE_API_KEY` and `DASHSCOPE_BASE_URL`               | `qwen-plus`                        |
| `openai-compatible` | harness  | `OPENAI_COMPATIBLE_BASE_URL` and `OPENAI_COMPATIBLE_MODEL` | `openai-compatible/<served model>` |
| `claude-cli`        | `claude` | `claude` on `PATH`, signed in                              | `claude-sonnet-5-5`                |
| `codex-cli`         | `codex`  | `codex` on `PATH`, signed in                               | `gpt-6.1-sol`                      |

`claude-cli` and `codex-cli` run the session through that agent CLI with the CLI's own
sign-in, on the default model of `anthropic` and `openai`, so the two rows of a pair
compare.

For OpenRouter, set `OPENAI_COMPATIBLE_BASE_URL=https://openrouter.ai/api/v1`,
`OPENAI_COMPATIBLE_API_KEY`, and `OPENAI_COMPATIBLE_MODEL` to a model id such as
`qwen/qwen3-coder`. For a local Ollama server, set
`OPENAI_COMPATIBLE_BASE_URL=http://127.0.0.1:11434/v1` and `OPENAI_COMPATIBLE_MODEL` to
a pulled model such as `qwen3:latest`. Other provider variables, such as
`KIMI_BASE_URL`, are passed through unchanged. Kimi's three-request-per-minute
organization limit is too low for a session; use a higher quota.

## Run

Run one provider and one case:

```sh
AGENTTY_BENCHMARK_PROVIDER=muse \
AGENTTY_BENCHMARK_CASE=code_search \
  cargo test --locked -p agentty --test live_benchmark
```

Leave both unset to run every case on every configured harness provider. Other settings:

- `AGENTTY_BENCHMARK_MODEL` replaces the selected provider's default model; it requires
  `AGENTTY_BENCHMARK_PROVIDER`, because one model id belongs to one provider.
- `AGENTTY_BENCHMARK_REPETITIONS` (default `1`) repeats the whole selection; each record
  holds its `repetition`, starting at `1`.
- `AGENTTY_BENCHMARK_REVISION` (default `HEAD`) selects the commit the clones check out.
- `AGENTTY_BENCHMARK_OTLP_ENDPOINT` exports each run's traces through `--otlp-endpoint`.
- `AGENTTY_BENCHMARK_KEEP=1` keeps each scratch directory and records it as `scratch`;
  open a kept session with `AGENTTY_ROOT=<scratch>/root agentty`.
- `AGENTTY_BENCHMARK_RESULTS` (default `target/agentty-live-benchmark/results.jsonl`)
  names the results file.

## Results

Each run prints `RESULT` with one JSON object and appends it to the results file. The
object holds `provider`, the backend as `agent` (`harness`, `claude`, or `codex`),
`model`, `case`, `repetition`, `revision`, `passed`, the failed check as `detail`,
`exit_code`, and the path of the run's `log`, which holds its streamed output. It also
holds every field of the run's
[JSON summary](../../../../docs/site/content/docs/usage/headless-runs.md#json-summary),
such as `outcome`, `answer`, `questions`, `failure`, `requests` with their
`finish_reason`, `rejected_tool_calls`, `tokens`, `cost`, `wall_ms`, and `diff`;
`requests`, `rejected_tool_calls`, and `turns` are empty on an agent CLI. A run that
wrote no summary, such as one whose model is unavailable, records only the selection and
fails.

After the last run, the process prints one `SUMMARY` line for each provider and case
with its `passed` and `total` runs across the repetitions, then one `SUMMARY` line with
the overall `passed`, `total`, and `results` file. It exits with an error when any run
failed.
