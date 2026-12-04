+++
title = "Headless Runs"
description = "Run one session from a script without the terminal UI, on the harness or an agent CLI, and read its outcome."
weight = 6
+++

<a id="usage-headless-runs"></a> `agentty run` runs one session without the terminal UI,
on the native harness or on an agent CLI such as Claude Code. The session takes the same
path as one you start in the terminal: the same prompts, tools, worktree, commits,
focused review, and transition to Review. It is stored in Agentty's database, so you can
open it in the terminal UI afterwards. Like the terminal UI, it needs the Agentty root
to itself, so close the terminal UI first.

<!-- more -->

## Run a Session

Pass the project's checkout, a harness model id from `/model`, and the first message:

```bash
agentty run --project ~/code/app --model muse-spark-1.3 \
  --prompt "Add a --verbose flag and a test for it" \
  --follow-up "Update the README for the flag" \
  --json-out run.json
```

| Option                                | Purpose                                                                                     |
| ------------------------------------- | ------------------------------------------------------------------------------------------- |
| `--agent KIND`                        | Backend: `harness` (default), `claude`, `codex`, or `antigravity`.                          |
| `--prompt TEXT`, `--prompt-file FILE` | First message; give exactly one.                                                            |
| `--follow-up TEXT`                    | Message sent once the previous turn reached Review; repeatable.                             |
| `--effort LEVEL`                      | Reasoning effort: `low`, `medium`, `high`, `xhigh`, or `max`.                               |
| `--answer-questions first\|fail`      | Answer each question with its first option, or stop (default).                              |
| `--json-out FILE`                     | Write a JSON summary of the run.                                                            |
| `--otlp-endpoint URL`                 | Export traces as the terminal UI does; see [Telemetry](@/docs/usage/workflow.md#telemetry). |

The model must be available to the harness, so set its provider's key first; see
[Backends](@/docs/agents/backends.md). To run the session on an agent CLI instead, name
it with `--agent` and pass one of its `/model` ids; the CLI must be on `PATH` and signed
in:

```bash
agentty run --project ~/code/app --agent claude --model claude-sonnet-5-5 \
  --prompt "Add a --verbose flag and a test for it"
```

A model the agent does not offer stops the run and lists the ones it does. Prompts,
answers, workflow notices, and progress lines stream to standard output as the session
runs. The run waits for each turn's commit and focused review, including turns that
apply review suggestions automatically, before it sends the next message.

## Exit Codes

| Code | Meaning                                                                    |
| ---- | -------------------------------------------------------------------------- |
| `0`  | Every message ran and the session waits in Review.                         |
| `1`  | The run could not start or report, such as for an unavailable model.       |
| `2`  | The arguments are invalid.                                                 |
| `3`  | A turn failed, or its work stopped reporting.                              |
| `4`  | A turn was cut off: a run limit, the context window, or a repetition stop. |
| `5`  | The session asked a question the run did not answer.                       |

A failed or cut-off turn ends the run without sending later follow-ups. On an agent CLI,
a turn failed, or was cut off when it was stopped, only when it left its backend's
error. A turn that completes without answer text or changes still counts as run, and the
next message is sent.

### Stalled Work

A run has no time limit: a turn may work for hours. While a turn's work runs, Agentty
records a heartbeat for it every 30 seconds, also while it waits for a long model
response or command. If the work is still marked running but has recorded no heartbeat
for five minutes, the run watches it for two more. It stops waiting only if no heartbeat
arrives in that time and the session shows nothing new either: no message, progress
line, queue, or status change. This happens when the work died or its end could not be
recorded. A computer that slept does not end a run: its work reports again soon after it
wakes.

The run then exits with `3`, and `failure` and the last output line name the stalled
operation and how long it was silent. The summary is still written, with every turn and
request recorded until then. The session stays in the database, and Agentty marks its
unfinished work as failed the next time it starts.

## JSON Summary

`--json-out` writes the session's id, `agent`, and model, the `outcome`, the latest
`answer`, open `questions`, the `failure` kind of the last turn, each turn's status, the
`focused_review`, token and cost totals, wall time, and the diff stat against the base
branch. `tokens` holds `input`, `output`, and, when the backend reports them,
`cache_read`, `cache_write`, and `reasoning`. `rejected_tool_calls` lists the tool calls
the harness answered with an error instead of running. `repaired_tool_calls` lists the
calls whose arguments the harness repaired before the tool read them, each with its
`tool` and the kinds of `repairs` (`decoded_string`, `converted_scalar`, or
`dropped_placeholder`), never the arguments.

Agentty reads `turns`, `requests`, `rejected_tool_calls`, and `repaired_tool_calls` from
the harness, so they are empty on an agent CLI, where `failure` is the notice the failed
turn left in the transcript.

### Requests

`requests` lists every model request of the session's turns in order, including those of
a turn that failed. The requests of a turn that was stopped while it ran, or whose
record Agentty could not store, are not listed, and neither is a request the provider
rejected without a response, such as one with a rejected key. A figure the harness did
not record is `null`, never `0`.

| Field                 | Meaning                                                                                                             |
| --------------------- | ------------------------------------------------------------------------------------------------------------------- |
| `purpose`             | Work the request served: `Turn`, `ContextSummary`, or `Compaction`.                                                 |
| `model`               | Model the request was sent to, such as a summary model.                                                             |
| `response_model`      | Model the provider reported it answered with.                                                                       |
| `finish_reason`       | Why the provider stopped, such as `stop`, `tool_calls`, or `length`.                                                |
| `response_type`       | What the response carried: `ToolCall` or `Output`.                                                                  |
| `rejected_output`     | Whether the harness rejected the output and asked again.                                                            |
| `tokens`              | `input`, `output`, `cache_read`, `cache_write`, and `reasoning` of the response; cached tokens are part of `input`. |
| `discarded_responses` | The same counts for each earlier response that failed mid-stream and was sent again; `tokens` leaves them out.      |
| `duration_ms`         | Time the request took.                                                                                              |
| `cost_micro_usd`      | Price of the request in millionths of a US dollar, discarded responses included.                                    |
| `cost_pricing`        | Source of the price: `built_in`, `host`, or `endpoint` for an amount the endpoint charged.                          |

The harness records neither a request's time to first token nor how often it was
retried, so the summary has no such fields; `discarded_responses` shows only the retries
that followed a response that had started.
