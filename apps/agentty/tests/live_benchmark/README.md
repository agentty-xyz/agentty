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
names its one commit, so the repository's checks have a base to compare a session's work
with. The project's fast, review, and smart agents are set to the backend and model
under test, so every model call of a run goes to one provider.

| Case              | Task                                                                      | Passes when                                                                                                             |
| ----------------- | ------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| `code_search`     | Find where a finished Harness turn fails because the base branch moved.   | Exit 0, no changed files, and the answer names the expected file and function.                                          |
| `design_question` | Propose ways to cap a session's model spending, then ask which to pursue. | Exit 5 with `--answer-questions fail`, no changed files, and a question with two or more options.                       |
| `edit_and_test`   | Add `ReasoningLevel::is_at_least` to `ag-contracts` with a unit test.     | Exit 0, both files contain the method, and `cargo test -p ag-contracts --lib reasoning` passes in the session worktree. |
| `turn_trace`      | Name six items a Harness turn passes through, from worker to provider.    | Exit 0, no changed files, and the answer holds each item's name and file path; `detail` lists the missing ones.         |

### Expected answers

A session can read every file of its clone, so the text a case scores an answer against
is written in one answers file only, by case name; `answer.rs` holds its location. The
clone leaves that file out: its one commit is written without it and has no parent, so
neither the checkout nor Git history holds it. The file names the current location of
the `code_search` failure and of the `turn_trace` items; update it when the code moves.
A run is scored with the answers file of the revision it clones, so an older revision
keeps its own answers.

Each entry lists its texts as `distinctive`, which occur in no other file of the
repository, or `common`, such as an ordinary word. An entry may also list `items`,
declarations the answer must name together with the file that holds each; an item's file
counts as a distinctive text and its name as a common one. Keep distinctive text out of
every other file, including this one and `case.rs`. The `live_benchmark::clone_test`
tests, which run with the ordinary tests and call no model, fail when another file
contains one distinctive text or when no file contains a common one, and check that a
prepared clone holds no object of a left-out file. A case whose prompt already states
what is scored, such as `edit_and_test`, needs no entry.

`turn_trace` is the search-heavy case: the items are declared in five crates, the trace
also passes through `ag-runtime`, and each item is found from the one before it. A file
path matches when the answer contains it relative to the repository, so an absolute path
passes too. Before scoring an answer, the check looks for each item's declaration in the
clone, and fails every run with `the case is stale` and the missing declarations when
the revision has renamed or moved one. The `live_benchmark::case_test` tests run the
same check on the current checkout without a model, so CI fails when a change makes the
case stale; update the case's `items` in the answers file then.

Leaving the answers file out protects the clone only. A session may read files anywhere
on the machine, so the source checkout, its Git history, and the answers of earlier runs
in the results file stay within its reach. When a result matters, read the run's log for
reads outside its clone.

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
  `AGENTTY_BENCHMARK_PROVIDER`, because one model id belongs to one provider, such as
  `kimi-k3.1-pro` or `kimi-k3` for `kimi`.
- `AGENTTY_BENCHMARK_REPETITIONS` (default `1`) repeats the whole selection; each record
  holds its `repetition`, starting at `1`.
- `AGENTTY_BENCHMARK_REVISION` (default `HEAD`) selects the commit the clones check out.
- `AGENTTY_BENCHMARK_UNPROTECTED_REVISION=1` allows a revision from before the expected
  answers were hidden, which otherwise fails: its clone spells them out, and today's
  answers score its older code. Each run prints `WARN` and records
  `clone_protected: false`.
- `AGENTTY_BENCHMARK_OTLP_ENDPOINT` exports each run's traces through `--otlp-endpoint`.
- `AGENTTY_BENCHMARK_EXCHANGES=1` records each harness run's provider requests and
  responses under a `.exchanges` directory beside its log, through
  [`AG_HARNESS_EXCHANGE_DIR`](../../../../docs/site/content/docs/usage/headless-runs.md#provider-exchanges);
  the files hold the prompts and the cloned repository's content.
- `AGENTTY_BENCHMARK_KEEP=1` keeps each scratch directory and records it as `scratch`;
  open a kept session with `AGENTTY_ROOT=<scratch>/root agentty`.
- `AGENTTY_BENCHMARK_RESULTS` (default `target/agentty-live-benchmark/results.jsonl`)
  names the results file.
- `AGENTTY_BENCHMARK_SPEND_LIMIT` (default `10`) is the most one invocation spends, in
  US dollars, such as `2.50`; `none` runs without a limit. See
  [Spend limit](#spend-limit).
- `AGENTTY_BENCHMARK_DELEGATION` (default `off`) lists the delegation modes each case
  runs in; see [Delegation](#delegation).

### Spend limit

Before it starts each run, the benchmark adds up the `cost` of the finished runs: the
`charge_micro_usd` of metered work plus the `api_equivalent_micro_usd` of work an agent
CLI's subscription paid for. Once that reaches the limit, it starts no further run.
While a limit is set, each harness run gets what is left of it as its `--max-cost-usd`
cap, so the harness stops the session before a model request that would pass the limit;
a delegated helper's request that would pass it ends only that `delegate` call. A run
stopped this way (`outcome` `cost_cap`) also starts no further run. The last request may
still cost more than the harness estimated and take the total past the limit. An agent
CLI reports its cost only when the session ends, so it is never stopped for its cost,
and its run may take the total past the limit.

A run whose summary holds neither figure, or that wrote no summary, has an unknown cost,
never zero. It prints `WARN` and, while a limit is set, the benchmark starts no further
run either: an unknown cost could be any amount, and stopping costs only a rerun, while
going on could spend past the limit unseen. A provider that never reports prices, such
as a local server, therefore stops the benchmark after its first run unless the limit is
`none`. A harness run that failed, or stopped at its cost cap, before its first request
costs nothing: its summary's `outcome` is `failed` or `cost_cap`, with no `requests`, no
input or output `tokens`, and no `unreported_requests`. An agent CLI run never counts as
free this way, because its summary lists no requests. The total is a lower bound when a
run's cost is unknown or its usage went partly unreported.

## Delegation

`AGENTTY_BENCHMARK_DELEGATION` takes a comma-separated list of modes for the
experimental `--delegate` flag of `agentty run`. Each selected case runs once per listed
mode and repetition, so one case on one commit compares:

- `off`: without the `delegate` tool, the default.
- `same`: with the tool, answered by the run's own model.
- `smaller`: with the tool, answered by the provider's smaller model through
  `--delegate-model`.

| Provider    | Smaller model        |
| ----------- | -------------------- |
| `anthropic` | `claude-haiku-5-5`   |
| `openai`    | `gpt-6-luna`         |
| `chatgpt`   | `chatgpt/gpt-6-luna` |
| `kimi`      | `kimi-k3.1-pro`      |
| `qwen`      | `qwen3.8-flash`      |

A smaller model must be a current entry of the provider's harness catalog that makes
tool calls and costs less by list price than the provider's default model; a test in
`ag-agent` checks the table in `crates/ag-agent/tests/support/benchmark_models.rs`
against the catalog. `muse` and `openai-compatible` have no such model, a run whose
model already is the smaller one has none either, and an agent CLI never delegates; each
prints `SKIP` for the modes it cannot run and still runs the others.

With the variable unset, the output and the records are as without delegation. With it
set, each `RUN` line ends with `delegation=<mode>`, and each record holds the mode as
`delegation_mode` and the model named for delegated questions as `delegate_model`. From
the run's summary a record always holds `delegation`, `turn_usage`, with the tokens and
cost of the session's own requests as `lead` and with the helpers' added as `total`,
`delegate_calls` with each call's `status`, `corrections`, `model_requests`, and
`tool_calls`, and `requests`, whose entries are marked `delegated` and name the `model`
that answered. A log is named `<provider>-<case>-<mode>-<repetition>.log` except in
`off`, which keeps `<provider>-<case>-<repetition>.log`. When the variable is set, the
process prints one `SUMMARY delegation=<mode>` line with the mode's `passed` and `total`
runs before the overall `SUMMARY` line.

## Results

Each run prints `RESULT` with one JSON object and appends it to the results file. The
object holds `provider`, the backend as `agent` (`harness`, `claude`, or `codex`),
`model`, `case`, `repetition`, `revision`, `passed`, the failed check as `detail`,
`exit_code`, and the path of the run's `log`, which holds its streamed output.
`revision` is the commit of this repository; the clone does not hold it.
`clone_revision` is the clone's own commit, the same for every run of one revision:
compare a kept session's work with `git diff <clone_revision>` in its worktree.
`clone_protected` tells whether the clone left the expected answers out. The object also
holds every field of the run's
[JSON summary](../../../../docs/site/content/docs/usage/headless-runs.md#json-summary),
such as `outcome`, `answer`, `questions`, `failure`, `requests` with their
`finish_reason`, tokens, duration, and cost, `rejected_tool_calls`,
`repaired_tool_calls`, `truncated_tool_call_responses`, `tokens`, `cost`, `wall_ms`, and
`diff`; `requests`, `rejected_tool_calls`, `repaired_tool_calls`, and `turns` are empty
on an agent CLI, and `truncated_tool_call_responses` is `0`. A run that wrote no
summary, such as one whose model is unavailable, records only the selection and fails.

After the last run, the process prints one `SUMMARY` line for each provider and case
with its `passed` and `total` runs across the repetitions, one `SUMMARY` line with the
spend, and one with the overall `passed`, `total`, and `results` file. The spend line
holds `spent_usd`, `limit_usd`, `unknown_cost_runs`, `lower_bound`, `stopped`
(`spend_limit` or `unknown_cost` when the limit stopped the benchmark early, else
`none`), and `not_run`, the selected runs it did not start. The results file keeps every
finished run's record. It exits with an error when any run failed or the spend limit
stopped it.
