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

| Option                                | Purpose                                                                             |
| ------------------------------------- | ----------------------------------------------------------------------------------- |
| `--project PATH`                      | Required. Checkout of the project to run in.                                        |
| `--model ID`                          | Required. Model id the backend offers, from `/model`.                               |
| `--agent KIND`                        | Backend: `harness` (default), `claude`, `codex`, or `antigravity`.                  |
| `--prompt TEXT`, `--prompt-file FILE` | First message; give exactly one.                                                    |
| `--follow-up TEXT`                    | Message sent once the previous turn reached Review; repeatable.                     |
| `--effort LEVEL`                      | Reasoning effort: `low`, `medium`, `high`, `xhigh`, or `max`.                       |
| `--answer-questions first\|fail`      | Answer each question with its first option, keeping the sandbox, or stop (default). |
| `--max-cost-usd USD`                  | Stop the run before its model work costs more; see [Cost Cap](#cost-cap).           |
| `--delegate`                          | Experimental: offer the `delegate` tool; see [Delegation](#delegation).             |
| `--delegate-model ID`                 | Experimental: model that answers delegated questions; needs `--delegate`.           |
| `--json-out FILE`                     | Write a JSON summary of the run.                                                    |
| `--otlp-endpoint URL`                 | Export traces as the terminal UI does; see [Telemetry](@/docs/usage/telemetry.md).  |

The model must be available to the harness, so set its provider's key first; see
[Harness API keys](@/docs/agents/harness-agent.md#backends-harness-api-keys). To run the
session on an agent CLI instead, name it with `--agent` and pass one of its `/model`
ids; the CLI must be on `PATH` and signed in:

```bash
agentty run --project ~/code/app --agent claude --model claude-sonnet-5-5 \
  --prompt "Add a --verbose flag and a test for it"
```

With `--answer-questions first`, the question that asks to run a command outside the
sandbox is answered with its declining option, so the command stays in the sandbox. If
that question offers no declining option, or asks again for a command the run already
declined, the run leaves it unanswered and exits with code `5`. Every other question,
including a confirmation the model writes itself, takes its first option.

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
answered, as the harness catalog id `provider/model`. `turn_usage` covers the entries of
`requests`, which leave out utility work such as titles and reviews: `lead` covers the
session's own requests and `total` adds the helpers', each with `requests`, `tokens`,
and `cost_micro_usd`, which is `null` when the harness left a request unpriced. Its
`tokens` count each request's `discarded_responses` too, as `cost_micro_usd` does,
because the provider billed them; an entry's own `tokens` leaves them out.
`delegate_calls` lists each `delegate` call with its `status` (`verified`, `unverified`,
or `not_found` for an answer, and otherwise why there was none, such as
`limit_reached`), the `corrections` asked of the helper, and its `model_requests` and
`tool_calls`. On an agent CLI, `requests` and `delegate_calls` are empty, and
`turn_usage` counts nothing: `requests`, `input`, and `output` are `0`, and the other
token counts and `cost_micro_usd` are `null`.

## Exit Codes

| Code | Meaning                                                                    |
| ---- | -------------------------------------------------------------------------- |
| `0`  | Every message ran and the session waits in Review.                         |
| `1`  | The run could not start or report, such as for an unavailable model.       |
| `2`  | The arguments are invalid.                                                 |
| `3`  | A turn failed, or its work stopped reporting.                              |
| `4`  | A turn was cut off: a run limit, the context window, or a repetition stop. |
| `5`  | The session asked a question the run did not answer.                       |
| `6`  | The run stopped at its `--max-cost-usd` cap.                               |

A failed or cut-off turn ends the run without sending later follow-ups. On an agent CLI,
a turn failed, or was cut off when it was stopped, only when it left its backend's
error. A turn that completes without answer text or changes still counts as run, and the
next message is sent.

### Cost Cap

`--max-cost-usd` takes a US dollar amount above `0` with at most six decimal places,
such as `5`, `0.25`, `.5`, or `5.`. Every model request of the run's harness work draws
from one shared budget: turns, focused reviews, titles, and commit messages, also when
they run at the same time. Before each request is sent, it reserves its estimated cost;
once it is answered, the reservation is replaced by what it cost. A request is sent only
while what is spent, what other requests reserved, and its own estimate stay within the
cap, and waits while only open reservations keep it out. A request whose estimate passes
the cap beside what is spent is not sent: its turn stops with the
`budget_exhausted:cost` failure, and other work, such as a review, fails. A delegated
helper's request that the cap refuses ends only that `delegate` call, with the status
`limit_reached` in `delegate_calls`; the turn goes on while its own requests fit the
cap.

When a turn stops that way, the run sends no later follow-up, writes a `[Cost Cap]` line
with the cap, the spend, and what the refused request was estimated at, and exits with
`6`. Work outside the turn that the cap refuses, such as its review, leaves the turn's
own outcome.

An estimate reserves the model's whole output limit, so a cap below one request's
estimate refuses the first request, and the `[Cost Cap]` line names that estimate. Spend
passes the cap only by what requests cost beyond their estimates. A model without prices
reserves nothing: only an amount its endpoint reports it charged counts, so its requests
are sent until that amount passes the cap. Utility work that runs on an agent CLI, such
as a focused review the project sends to Claude Code, is not capped.

The cap needs the native harness. An agent CLI reports what a turn cost only once the
turn ended, so `--max-cost-usd` with `--agent claude`, `codex`, or `antigravity` is
rejected as an invalid argument, exit code `2`, before the run starts.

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

`--json-out` writes one JSON object with these top-level fields:

| Field                           | Meaning                                                                                                                                                                                                                                                                                                                                        |
| ------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `session_id`                    | Id of the session, which the terminal UI opens.                                                                                                                                                                                                                                                                                                |
| `agent`                         | Backend the session ran on: `harness`, `claude`, `codex`, or `antigravity`.                                                                                                                                                                                                                                                                    |
| `model`                         | Model id the session ran.                                                                                                                                                                                                                                                                                                                      |
| `outcome`                       | How the run ended: `review`, `failed`, `incomplete`, `question`, or `cost_cap`.                                                                                                                                                                                                                                                                |
| `exit_code`                     | Process exit code of `outcome`; see [Exit Codes](#exit-codes).                                                                                                                                                                                                                                                                                 |
| `answer`                        | Latest answer of the session, or `null`.                                                                                                                                                                                                                                                                                                       |
| `questions`                     | Questions the session still asks.                                                                                                                                                                                                                                                                                                              |
| `failure`                       | Failure kind of the last turn, with the limit a `budget_exhausted` failure reached after a colon, such as `budget_exhausted:cost`. On an agent CLI, the notice the failed turn left in the transcript.                                                                                                                                         |
| `focused_review`                | The focused review of the session's changes, or `null` when none finished.                                                                                                                                                                                                                                                                     |
| `cost`                          | Object whose amounts are in millionths of a US dollar: `charge_micro_usd`, `api_equivalent_micro_usd` (API price of work a subscription paid for), and the `--max-cost-usd` cap as `cap_micro_usd` (`null` without one), with `incomplete`, `unreported_requests`, and `upper_bound` (`true` when cache reads were priced at the input price). |
| `tokens`                        | `input`, `output`, and, when the backend reports them, `cache_read`, `cache_write`, and `reasoning`.                                                                                                                                                                                                                                           |
| `wall_ms`                       | Milliseconds from the first message until the session settled.                                                                                                                                                                                                                                                                                 |
| `diff`                          | `files`, `added_lines`, and `deleted_lines` against the base branch.                                                                                                                                                                                                                                                                           |
| `turns`                         | Every harness turn; see [Turns](#turns). Empty on an agent CLI.                                                                                                                                                                                                                                                                                |
| `requests`                      | Every model request of those turns; see [Requests](#requests). Empty on an agent CLI.                                                                                                                                                                                                                                                          |
| `rejected_tool_calls`           | Tool calls the harness answered with an error instead of running. Empty on an agent CLI.                                                                                                                                                                                                                                                       |
| `repaired_tool_calls`           | Calls whose arguments the harness repaired before the tool read them, each with its `tool` and the kinds of `repairs` (`decoded_string`, `converted_scalar`, or `dropped_placeholder`), never the arguments. Empty on an agent CLI.                                                                                                            |
| `truncated_tool_call_responses` | Count of responses the provider cut off at their output limit inside a tool call, whose calls never ran. `0` on an agent CLI.                                                                                                                                                                                                                  |

A call with malformed arguments is not counted in `truncated_tool_call_responses` but
listed in `rejected_tool_calls`, so a high count points to an output limit that is too
small rather than to a model that writes invalid arguments.

### Requests

`requests` lists every model request of the session's turns in order, including those of
a turn that failed. The requests of a turn that was stopped while it ran, or whose
record Agentty could not store, are not listed, and neither is a request the provider
rejected without a response, such as one with a rejected key. A figure the harness did
not record is `null`, never `0`.

| Field                     | Meaning                                                                                                             |
| ------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| `purpose`                 | Work the request served: `Turn`, `ContextSummary`, `Compaction`, or `Delegated` for a helper's request.             |
| `delegated`               | Whether a `delegate` helper sent the request rather than the session's own turn.                                    |
| `model`                   | Model the request was sent to, such as a summary model.                                                             |
| `response_model`          | Model the provider reported it answered with.                                                                       |
| `finish_reason`           | Why the provider stopped, such as `stop`, `tool_calls`, or `length`.                                                |
| `response_type`           | What the response carried: `ToolCall` or `Output`.                                                                  |
| `rejected_output`         | Whether the harness rejected the output and asked again.                                                            |
| `tokens`                  | `input`, `output`, `cache_read`, `cache_write`, and `reasoning` of the response; cached tokens are part of `input`. |
| `discarded_responses`     | The same counts and `output_chars` for each response that was discarded; `tokens` leaves them out.                  |
| `unreported_responses`    | Responses to the request, discarded ones included, whose provider reported no usage.                                |
| `duration_ms`             | Time the request took, retries and the waits between them included.                                                 |
| `attempts`                | Times the request was sent until its response: `1` when it was not retried.                                         |
| `retry_wait_ms`           | Time the request waited between its attempts, on rate-limit resets and retry backoff.                               |
| `time_to_first_output_ms` | Time from sending the attempt that answered until its response started streaming.                                   |
| `cost_micro_usd`          | Price of the request in millionths of a US dollar, discarded responses included.                                    |
| `cost_pricing`            | Source of the price: `built_in`, `host`, or `endpoint` for an amount the endpoint charged.                          |

`discarded_responses` lists each response that started and was then discarded: one that
failed mid-stream and was sent again, and one that was cut off after its output started,
such as a stream that dropped or was stopped for repeating itself. A response that
reported usage carries it. One that reported none has `null` counts, never `0`, and
`output_chars` says how many characters of text, reasoning, and tool arguments it had
streamed; no token count is estimated from them. A response that failed before any
output and reported no usage is not listed.

A provider may charge for a response that reported no usage, so `cost_micro_usd` is a
lower bound while `unreported_responses` is not `0`. What the request's other responses
reported stays counted and priced: a request answered with usage after a cut-off
response keeps its tokens and cost, and a request whose only response was cut off leaves
the cost of the turn's other requests in the total.

In the run's `cost`, `unreported_requests` counts the requests, of turns and of other
work such as titles, whose answer reported no usage. Each counts once, a discarded
response without usage adds none, and its charge is in no figure. `incomplete` is `true`
when the figures are lower bounds because usage went unreported: `unreported_requests`
is not `0`, or a listed request has an unreported response. Work without a price does
not set it; `charge_micro_usd` is `null` when nothing was priced.

`attempts` counts every retry: after a connection failure, after a rate limit or another
retried status, and after a response that failed mid-stream. `time_to_first_output_ms`
ends at the first stream event that starts or continues text, reasoning, or a tool call;
it is `null` for a response that arrived as one body instead of a stream, or that
carried no output. All three are `null` for turns recorded before Agentty measured them.

A request that failed without a response is not listed, so its retries show on its turn
instead: in `turns[].attempts` and `retry_wait_ms`, described under [Turns](#turns), and
in the failure the turn printed, which says how many times the request was sent and how
long it waited between the attempts in total when it was sent more than once.

### Turns

`turns` lists every harness turn of the session in order, each with its `status`
(`completed`, `failed`, or `interrupted`) and the `failure` kind of a turn that did not
complete. A turn that failed on a model request also carries that request's delivery, so
a failure after retries shows how hard the request was tried:

| Field           | Meaning                                                                      |
| --------------- | ---------------------------------------------------------------------------- |
| `attempts`      | Times the failed request was sent, the first included: `1` when not retried. |
| `retry_wait_ms` | Time the failed request waited between its attempts in total.                |

Both are `null` for a turn that completed or failed on something other than a model
request, when the provider reported no count, and for turns recorded before Agentty
stored them.

## Provider Exchanges

To see exactly what the harness sends a model provider and what comes back, name a
directory by its absolute path in `AG_HARNESS_EXCHANGE_DIR`. Nothing is recorded when
the variable is unset, blank, or a relative path.

```bash
AG_HARNESS_EXCHANGE_DIR=~/tmp/exchanges agentty run --project ~/code/app \
  --model muse-spark-1.3 --prompt "Add a --verbose flag and a test for it"
```

Each process records into a directory of its own inside the one you name, called by its
start time and process id, such as `1796371200-4242`. There, every HTTP request to the
provider is one numbered exchange, in the order sent, and each attempt of a retried
request is its own:

| File                                 | Content                                                                      |
| ------------------------------------ | ---------------------------------------------------------------------------- |
| `0001-request-head.json`             | Provider origin, API route, and request headers.                             |
| `0001-request.json`                  | Request body as sent.                                                        |
| `0001-response-head.json`            | Status and diagnostic headers, or the `error` of a request left unanswered.  |
| `0001-response.sse`, `.json`, `.txt` | Response body as read, written while it arrives: the raw events of a stream. |

- **Withheld:** the endpoint beyond its scheme, host, and port, so its credentials, base
  path, and query; the value of every request header (written as `<redacted>`) except
  `accept`, `content-type`, `user-agent`, `anthropic-version`, `anthropic-beta`, and
  `session-id`; and every response header except the content type, date, request
  identifiers, and rate-limit and retry headers.
- **Written as they are:** request and response bodies. They hold your prompts,
  Agentty's instructions, the repository content the session read, and the model's
  output, so delete the directory when you are done.

Where the directory may be:

- **Outside the project and Agentty's data.** A directory that overlaps the session's
  worktree, the `--project` checkout of a run without one, or Agentty's data directory
  is refused, and so is any path with a `..` component. The commands a session runs get
  neither the variable nor access to the directory; a directory that cannot be hidden
  from them turns the recording off.
- **Yours alone.** Directories and files are created for your user only (modes `0700`
  and `0600`). A directory that exists must already be closed to other users
  (`chmod 700`), or it is refused. Files are only ever created, never overwritten or
  written through a link.

A refused directory, and a recording that ends because a file cannot be written or
writing falls behind the requests, is reported once as a `[Diagnostics Warning]` notice
in the session, and the run goes on without recording. Files are written shortly after
each request; before it exits, Agentty waits up to five seconds for the last ones. The
variable also applies to the terminal UI's harness sessions. Agent CLIs send their own
requests, so `--agent claude`, `codex`, and `antigravity` runs record nothing.
