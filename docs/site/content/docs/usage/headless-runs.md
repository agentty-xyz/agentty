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
| `--delegate`                          | Experimental: offer the `delegate` tool; see [Delegation](#delegation).                     |
| `--delegate-model ID`                 | Experimental: model that answers delegated questions; needs `--delegate`.                   |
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

## Delegation

`--delegate` is experimental and off by default. It offers the session's turns one more
tool, `delegate`: the model hands a question about the repository to a read-only helper,
which searches and reads in a context of its own and returns a short answer whose quoted
lines the harness checks against the worktree. The helper's requests count toward the
turn's usage and limits.

Without `--delegate-model`, the session's model answers delegated questions.
`--delegate-model` names another model of the same provider, written as `--model` is,
such as a smaller one. It is checked twice. Before the run creates its session, the id
must be a harness model that is available now, as `--model` must; otherwise the run
stops with exit code `1` and lists the available ones, and no session exists. When the
first turn starts, the harness adapter requires that the session model's provider serves
the model at the same endpoint, that the harness catalog lists it, and that it has
prices when the session's model has; otherwise the turn fails before its first request
and the run exits with `3`. Only the native harness delegates, so `--delegate` with an
agent CLI stops the run with exit code `1`. The choice applies to this run's session
alone and is not stored: the session runs without it when the terminal UI opens it
later.

The [JSON summary](#json-summary) lets runs with and without delegation be compared.
`delegation` holds the `mode` (`off` or `on`) and the `model` the run named. Each entry
of `requests` says whether a helper sent it (`delegated`) and names the `model` that
answered, as the harness catalog id `provider/model`. `turn_usage` sums the entries of
`requests`, which leave out utility work such as titles and reviews: `lead` covers the
session's own requests and `total` adds the helpers', each with `requests`, `tokens`,
and `cost_micro_usd`, which is `null` when the harness left a request unpriced.
`delegate_calls` lists each `delegate` call with its `status` (`verified`, `unverified`,
or `not_found` for an answer, and otherwise why there was none, such as
`limit_reached`), the `corrections` asked of the helper, and its `model_requests` and
`tool_calls`. Like `requests`, `turn_usage` and `delegate_calls` are empty on an agent
CLI.

## Exit Codes

| Code | Meaning                                                                    |
| ---- | -------------------------------------------------------------------------- |
| `0`  | Every message ran and the session waits in Review.                         |
| `1`  | The run could not start or report, such as for an unavailable model.       |
| `2`  | The arguments are invalid.                                                 |
| `3`  | A turn failed.                                                             |
| `4`  | A turn was cut off: a run limit, the context window, or a repetition stop. |
| `5`  | The session asked a question the run did not answer.                       |

A failed or cut-off turn ends the run without sending later follow-ups. On an agent CLI,
a turn failed, or was cut off when it was stopped, only when it left its backend's
error. A turn that completes without answer text or changes still counts as run, and the
next message is sent.

## JSON Summary

`--json-out` writes the session's id, `agent`, and model, the `outcome`, the latest
`answer`, open `questions`, the `failure` kind of the last turn, each turn's status, the
`focused_review`, token and cost totals, wall time, and the diff stat against the base
branch. `tokens` holds `input`, `output`, and, when the backend reports them,
`cache_read`, `cache_write`, and `reasoning`. `requests` lists the model requests of
completed turns with their `finish_reason`, and `rejected_tool_calls` lists the tool
calls the harness answered with an error instead of running. `repaired_tool_calls` lists
the calls whose arguments the harness repaired before the tool read them, each with its
`tool` and the kinds of `repairs` (`decoded_string`, `converted_scalar`, or
`dropped_placeholder`), never the arguments. A failed turn records only its failure
kind, not its requests.

Agentty reads `turns`, `requests`, `rejected_tool_calls`, and `repaired_tool_calls` from
the harness, so they are empty on an agent CLI, where `failure` is the notice the failed
turn left in the transcript.
