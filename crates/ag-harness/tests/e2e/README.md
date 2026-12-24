# Manual `ag-harness` E2E checks

These ignored tests make live requests to model providers and are excluded from normal
workspace test execution. Run them manually from the repository root with the required
provider credentials.

## Providers

Each provider has a smoke check and image checks. Run one with:

```sh
DEEPSEEK_API_KEY=... \
cargo test --locked -p ag-harness --test e2e deepseek::test_deepseek -- --exact --ignored --nocapture
```

| Provider           | Key                                      | Base URL (default)                                                            | Model variable (default)                                                                                             | Smoke checks                                                      | Image checks                                                                                                                    |
| ------------------ | ---------------------------------------- | ----------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------- |
| `DeepSeek`         | `DEEPSEEK_API_KEY`                       | `DEEPSEEK_BASE_URL` (`https://api.deepseek.com`)                              | `DEEPSEEK_MODEL` (`deepseek-flash`, or `deepseek-v4-pro`)                                                            | `deepseek::test_deepseek`                                         | `image::test_deepseek_flash_images`, on `deepseek-flash` only, the one `DeepSeek` model that reads images                       |
| Z.ai               | `ZAI_API_KEY`                            | `ZAI_BASE_URL` (`https://api.z.ai/api/paas/v4`)                               | `ZAI_MODEL` (`glm-5.3-flash`, or `glm-5.3`)                                                                          | `zai::test_zai`                                                   | `image::test_zai_flash_images`, on `glm-5.3-flash` only, the one GLM model here that reads images                               |
| `MiniMax`          | `MINIMAX_API_KEY`                        | `MINIMAX_BASE_URL` (`https://api.minimax.io/anthropic/v1`)                    | `MINIMAX_MODEL` (`MiniMax-M3.1-Flash`)                                                                               | `minimax::test_minimax`, `minimax::test_minimax_with_effort`      | `image::test_minimax_flash_images`                                                                                              |
| Tencent `TokenHub` | `TOKENHUB_API_KEY`                       | `TOKENHUB_BASE_URL` (`https://tokenhub-intl.tencentcloudmaas.com/v1`)         | `TOKENHUB_MODEL` (`hy4-flash`)                                                                                       | `tencent::test_tencent`, `tencent::test_tencent_reasoning_effort` | `image::test_tencent_hy4_flash_images`                                                                                          |
| Gemini             | `GEMINI_API_KEY`, a Google AI Studio key | `GEMINI_BASE_URL` (`https://generativelanguage.googleapis.com/v1beta/openai`) | `GEMINI_MODEL` (`gemini-4-neon`, or `gemini-4-carbon`)                                                               | `gemini::test_gemini`, `gemini::test_gemini_reasoning_effort`     | `image::test_gemini_images`                                                                                                     |
| Kimi               | `KIMI_API_KEY`                           | `KIMI_BASE_URL`, required                                                     | `KIMI_MODEL`, required by the smoke check, for example `kimi-k3.1-pro`; the feature checks default to `kimi-k3`      | `kimi::test_kimi`                                                 | `image::test_kimi_k3_images`, `test_kimi_k3_1_pro_images`, `test_kimi_k2_7_code_images`, `test_kimi_k2_7_code_highspeed_images` |
| Muse               | `MODEL_API_KEY`                          | `MODEL_API_BASE_URL` (`https://api.meta.ai/v1`)                               | `MODEL_API_MODEL` (`muse-spark-1.3`), read by `muse::test_muse` only; the feature checks always use `muse-spark-1.3` | `muse::test_muse`, `muse_read::test_muse_read`                    | `image::test_muse_images`                                                                                                       |
| Qwen               | `DASHSCOPE_API_KEY`                      | `DASHSCOPE_BASE_URL`, required                                                | `QWEN_MODEL` (`qwen-plus`) for the feature checks; `qwen::test_qwen` always uses `qwen-plus`                         | `qwen::test_qwen`                                                 | `image::test_qwen_images`                                                                                                       |

Run every smoke check of a module by naming it without `--exact`, such as `tencent::`.

- `minimax::test_minimax_with_effort` sends a low effort, so it checks that `MiniMax`
  accepts `output_config.effort` and the adaptive `thinking` object, which leaves out
  `display`.
- `tencent::test_tencent_reasoning_effort` and `gemini::test_gemini_reasoning_effort`
  send the greeting of their module's smoke check at the low reasoning effort.
- A Gemini tool loop replays each step's thought signature, so
  `test_malformed_tool_arguments` checks that Gemini accepts them.
- To reach Gemini through OpenRouter, point `GEMINI_BASE_URL` at
  `https://openrouter.ai/api/v1`, set `GEMINI_API_KEY` to an OpenRouter key, and
  `GEMINI_MODEL` to an OpenRouter model id such as `google/gemini-4-neon`. That id has
  the catalog entry of its native id, `gemini-4-neon`, so it gets the same reasoning
  effort and, in harness turns, the same `max_tokens`; OpenRouter returns its
  `reasoning_details`, which replay as the Gemini API's signatures do. The smoke checks
  send a single request outside a harness turn, so they carry no `max_tokens` for any
  model id; only the `features::` checks bound output.
- `muse_read::test_muse_read` lets Muse read this package's manifest and return its
  package name. `AG_HARNESS_GIT_EXECUTABLE` must be an absolute path to a
  host-controlled Git executable outside the worktree.

For the `features::` checks, an unset `AG_LIVE_PROVIDERS` selects `kimi`, `muse`, and
`qwen`. Every other provider runs only when named; a named `DeepSeek`, Z.ai, `MiniMax`,
Tencent, or Gemini without its key prints a `LIVE ... provider=<name> result=skipped`
line. A smoke check fails without its provider's required variables. The overflow cases
use each model's documented window: 1,048,576 tokens for `DeepSeek` and Gemini,
1,000,000 for Z.ai and `MiniMax`, and 983,040 for Tencent, the documented 960K maximum
input.

## Malformed tool arguments

`features::test_malformed_tool_arguments` answers the first request with a malformed
`read` call, then lets the live model continue. The provider must accept the replayed
call and its error result, the model must re-issue a valid read, and a second durable
turn must replay the stored malformed call. Like the other feature checks, it runs Git
from `/opt/homebrew/bin/git` and uses the provider variables above; name providers in
`AG_LIVE_PROVIDERS` (see [Local server](#local-server) for runs without a key):

```sh
AG_LIVE_PROVIDERS=muse,qwen \
cargo test --locked -p ag-harness --test e2e features::test_malformed_tool_arguments -- --exact --ignored --nocapture
```

## Context overflow

`features::test_context_overflow_classification` sends one turn of random words beyond
the model's window under an unbounded `ContextBudget`, so the provider rather than the
harness rejects it, and requires `ModelErrorType::ContextOverflow`. Kimi's input stays
below its two-million tokens-per-minute limit, which a larger input meets as a `429`
first:

```sh
AG_LIVE_ROUNDS=1 \
cargo test --locked -p ag-harness --test e2e features::test_context_overflow_classification -- --exact --ignored --nocapture
```

`features::test_context_overflow_recovery` declares a window twice the real one and
scripts one `read` per part file of random words until the request exceeds the real
window by about a third. The provider's rejection must lower the calibrated ceiling, and
the turn must re-send a reduced request and answer with the last part's code word. A
Kimi run sends one rejected request and a retry of about 220,000 input tokens; Qwen and
Muse retries approach a million tokens and can exceed the three-minute request timeout,
so run them deliberately:

```sh
AG_LIVE_PROVIDERS=kimi AG_LIVE_ROUNDS=1 \
cargo test --locked -p ag-harness --test e2e features::test_context_overflow_recovery -- --exact --ignored --nocapture
```

## Compaction

`features::test_compaction_checkpoint` stores three facts under a budget that evicts the
first, compacts, and requires a resumed handle to answer the first fact from the
checkpoint. It asks for the evicted fact on a fork, so the session under test replays no
`unknown` answer to the same question beside its checkpoint. A second compaction then
covers the recall turn and one more fact turn. Its source is mostly the first summary,
so a model may write a summary no smaller than it; the harness refuses that summary and
keeps the first checkpoint, which the case checks before it reports the round as
`result=inconclusive`. The refusal must also report plausible sizes, a source at least
the first summary plus the new turns and a summary at least the first summary, so a
harness that under-measures the source fails instead of turning every round
inconclusive:

```sh
AG_LIVE_PROVIDERS=muse \
cargo test --locked -p ag-harness --test e2e features::test_compaction_checkpoint -- --exact --ignored --nocapture
```

## Repeated tool calls

`features::test_repeated_tool_calls` injects three identical `read` calls before the
live model takes over, so the provider must accept the request-only nudge that follows
their results and the model must answer from what it already read. A second case asks
the live model to repeat one read six times; when it does, the harness must nudge it or
stop the turn with `RepeatedToolCalls`, and a model that declines to repeat is reported
as `result=inconclusive`:

```sh
AG_LIVE_PROVIDERS=muse,qwen \
cargo test --locked -p ag-harness --test e2e features::test_repeated_tool_calls -- --exact --ignored --nocapture
```

## Images

The `image` checks send ordered PNG and JPEG blocks through one-shot and durable turns
for every built-in configuration that enables image input. Each follow-up must answer
from replayed image history. They also confirm that `qwen3-max`, which accepts image
parts but invents their content, is rejected before any request, and that image history
switches from Qwen VL to Muse but not to a text-only registration. They use the provider
variables above; run the Kimi checks one at a time when the account rate limit is low:

```sh
cargo test --locked -p ag-harness --test e2e image:: -- --test-threads=1 --ignored --nocapture
```

## Anthropic and OpenAI

`ANTHROPIC_API_KEY` and `OPENAI_API_KEY` select the hosted providers, with optional
`ANTHROPIC_BASE_URL` and `OPENAI_BASE_URL`. Checks run on `claude-haiku-5-5` and
`gpt-6-luna` unless `ANTHROPIC_MODEL` or `OPENAI_MODEL` names another model.

The `hosted` checks take their models from the environment catalog, so every run is
priced, and cap every run and session turn at eight model requests and 200,000 tokens,
compaction included. They cover a streamed text turn (first and last text deltas at
least 200 ms apart), a nested structured output, reasoning replayed across three turns
after a tool loop (Claude's signed thinking), a large file read that a later write makes
stale and the next request clears within the budget, a prompt-cache read on a repeated
16 KB prefix, reasoning turns under a budget that evicts the oldest, sent until two more
turns and a recall follow the first eviction (Claude must accept the trimmed history
ahead of bound thinking), automatic compaction of a `claude-sonnet-5-5` or `gpt-6.1-sol`
session on the cheap summary model, usage and its catalog cost, and an invalid key
failing at once as a non-retryable `Auth` error. Without `AG_LIVE_PROVIDERS`, each
provider runs when its key is set; naming providers runs only those, and the invalid-key
check needs no real key. Every provider left out prints a `LIVE ... result=skipped`
line:

```sh
AG_LIVE_ROUNDS=1 \
cargo test --locked -p ag-harness --test e2e hosted:: -- --test-threads=1 --ignored --nocapture
```

A model decides for itself whether to reason, and the two reasoning checks test nothing
when it does not. Such a round prints `result=inconclusive` instead of `result=pass` and
does not fail the test: for `test_reasoning_replay`, when neither of the first two turns
returned reasoning, and for `test_history_trimming_with_reasoning`, when no eviction
left a turn with reasoning in the history. Wrong answers, a rejected request, cleared
reasoning, and a budget that evicts nothing fail either way. Both run OpenAI models at
high effort, because `gpt-6.1-sol` returned no reasoning for these tasks below it; rerun
a case whose rounds were all inconclusive.

`features::test_long_tool_loop_refit` asks for eight part files read whole, which
outweigh its budget, and weighs the part lines the recorded reads returned. When they
returned every part's bytes, no elision fails the round. A model that reads only slices,
such as the one line naming each code word, may never outgrow the budget; when such a
round elides nothing, it prints `result=inconclusive`. Lost code words and a large file
read without truncation fail either way.

The feature checks above, such as `features::test_bash_native_sandbox` and
`features::test_context_overflow_classification`, run the hosted providers only when
`AG_LIVE_PROVIDERS` names them. A Claude overflow sends about 4 MB of random words:

```sh
AG_LIVE_PROVIDERS=anthropic AG_LIVE_ROUNDS=1 \
cargo test --locked -p ag-harness --test e2e features::test_bash_native_sandbox -- --exact --ignored --nocapture
```

`image::test_anthropic_images` and `image::test_openai_images` run the image checks on
the selected models.

## Local server

The `local` entry runs the loop checks on a local OpenAI-compatible server, such as
Ollama, so they need no key and no paid call. It runs only when `AG_LIVE_PROVIDERS`
names `local`; otherwise it sends nothing. `OPENAI_COMPATIBLE_BASE_URL` defaults to
Ollama's `http://127.0.0.1:11434/v1`, and `OPENAI_COMPATIBLE_MODEL` to `qwen3:4b`, a
small model that supports tool calls (`ollama pull qwen3:4b`); a blank value counts as
unset. The base URL must end in the OpenAI-compatible version path: Ollama also answers
the probe at its root, such as `http://127.0.0.1:11434`, but serves no chat requests
there, so that form is skipped with a reason naming the `/v1` form.

Each case first lists the server's models. When no server answers, it does not serve the
model, or it reports that the model cannot call tools, the case prints a
`LIVE ... provider=local result=skipped` line with the reason and passes. The plain
answer sends no tools, so it also runs on a model without tool support.

`local::test_local_plain_answer` requests one validated structured answer, and
`local::test_local_tool_round_trip` requires a `read` call whose result reaches the
answer:

```sh
AG_LIVE_PROVIDERS=local AG_LIVE_ROUNDS=1 \
cargo test --locked -p ag-harness --test e2e local:: -- --test-threads=1 --ignored --nocapture
```

These feature checks also run on `local`, since they assert what the loop does:
`test_malformed_tool_arguments` and `test_repeated_tool_calls`. The rest print a skipped
line, because they check more than a small local model promises:

- `test_model_switch_roundtrip`: a code must be recalled across three turns and two
  model switches.
- `test_bash_native_sandbox` and `test_bash_unsandboxed_executor`: every step needs
  exactly one verbatim command.
- `test_context_budget_projection`: its two-turn budget is sized to hosted token counts
  and needs exact recall.
- `test_compaction_checkpoint`: the model's summary must keep every fact.
- `test_long_tool_loop_refit`: nine ordered reads must be recalled through elided
  results.
- `test_context_overflow_classification` and `test_context_overflow_recovery`: a local
  server may truncate oversized input instead of rejecting it.
- `test_estimate_margin_near_window`: it measures a fitted estimator against a hosted
  model's declared window.
- `test_image_host_request_recovery`: it requires image input.

```sh
AG_LIVE_PROVIDERS=local AG_LIVE_ROUNDS=1 \
cargo test --locked -p ag-harness --test e2e features:: -- --test-threads=1 --ignored --nocapture
```

The default `qwen3:4b` passes `test_local_tool_round_trip` and the cases that inject the
first tool call, `test_malformed_tool_arguments` and the injected half of
`test_repeated_tool_calls`, though it sometimes replies with reasoning alone. On any
model, read the `detail` before blaming the loop: a model that lists tool support may
still answer without calling a tool, with a guessed code word, or with no content at
all. The loop asks once more after an empty reply and fails the round with
`model returned no response content` only when the next one is empty too. Set
`AG_HARNESS_EXCHANGE_DIR` to an absolute directory outside the worktree to record the
requests and responses of a failing round.

Run all live-provider checks together only when every provider credential is configured:

```sh
cargo test --locked -p ag-harness --test e2e -- --test-threads=1 --ignored --nocapture
```
