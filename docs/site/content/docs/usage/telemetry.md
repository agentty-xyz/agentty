+++
title = "Telemetry"
description = "What Agentty sends to PostHog, and how to export session traces, metrics, and usage events to your own OTLP collector."
weight = 10
+++

Agentty has two independent telemetry channels:

| Channel        | Default  | Destination                      | Contents                              | Control               |
| -------------- | -------- | -------------------------------- | ------------------------------------- | --------------------- |
| PostHog events | Enabled  | Agentty PostHog project          | The usage events below                | `--disable-telemetry` |
| OTLP export    | Disabled | Your `--otlp-endpoint` collector | Session traces, metrics, usage events | `--otlp-endpoint URL` |

<!-- more -->

PostHog telemetry sends events to the Agentty PostHog project at
`https://us.i.posthog.com`. Release builds bundle its public, write-only project token;
debug builds, including tests, send nothing. Pass `--disable-telemetry` to turn it off
for a launch:

```bash
agentty --disable-telemetry
```

`--disable-telemetry` does not affect OTLP export; see
[Local Usage Events](#local-usage-events) and [Session Traces](#session-traces).

Every event includes `app_source` (`cli`), `app_version`, and `install_method` (`npm`,
`sh`, `cargo`, or `unknown`).

| Event                    | When sent                                                      | Additional properties                            |
| ------------------------ | -------------------------------------------------------------- | ------------------------------------------------ |
| `agentty_launch`         | After the database opens                                       | `ci`, `interactive`                              |
| `agentty_failure`        | When startup after the database opens or the terminal UI fails | `failure_category`, `stage`, `ci`, `interactive` |
| `agentty_session_start`  | When new session metadata is reserved                          | `session_type`, `agent`, `model`                 |
| `agentty_turn_start`     | When a first or follow-up message begins execution             | `agent`, `model`                                 |
| `agentty_turn_finish`    | When a turn and its post-processing complete successfully      | `agent`, `model`                                 |
| `agentty_turn_interrupt` | When an executing turn is stopped by the user                  | `agent`, `model`                                 |

- `ci` is `true` when `CI`, `GITHUB_ACTIONS`, `TF_BUILD`, `JENKINS_URL`, or
  `CODEBUILD_BUILD_ID` is set to a value other than empty, `0`, or `false`.
- `interactive` is `true` when standard input and output are both terminals.
- `failure_category` is `session`, `database`, `git`, `one_shot`, `no_agent`,
  `terminal`, or `workflow`; `stage` is `startup` or `runtime`. Failures before the
  database opens send nothing.
- `session_type` is `regular`, `draft`, or `fork`.
- `agent` and `model` identify the selected provider and model; any local model is sent
  as `openai-compatible`, never by name.

Each event carries a random installation ID, created on the first launch with telemetry
or `--otlp-endpoint` enabled and stored in Agentty's database, and sets
`$process_person_profile=false`. PostHog receives the request's IP address and derives
an approximate location from it. Agentty does not send error messages, stack traces,
project paths, session IDs, or prompts. The install method is inferred from the npm
package path, the shell install receipt, or Cargo install metadata, and describes
launches, not installations.

## Local Usage Events

When `--otlp-endpoint` ends in `/v1/traces`, Agentty also exports each event above as an
OTLP log record to the sibling `/v1/logs` URL, keeping any path prefix and query; for
example, `http://localhost:4318/v1/traces` sends events to
`http://localhost:4318/v1/logs`. This mirror is independent of PostHog, so it also runs
in debug builds and with `--disable-telemetry`.

Records use the event name as their body, `INFO` severity, and the PostHog properties,
plus `service.name`, `service.version`, a per-launch `service.instance.id`, and the
installation ID as `user.id`. Collectors without a logs pipeline reject them. For
authenticated endpoints, set `OTEL_EXPORTER_OTLP_LOGS_HEADERS`, falling back to
`OTEL_EXPORTER_OTLP_HEADERS`.

With a collector that forwards logs to Loki, count turns by model in Grafana with:

```logql
sum by (agent, model) (count_over_time({service_name="agentty"} |= "agentty_turn_start" [$__auto]))
```

## Signal Routes

`--otlp-endpoint` names the traces URL. Agentty derives the logs and metrics URLs from
it by replacing a trailing `/v1/traces` with `/v1/logs` and `/v1/metrics`, keeping the
scheme, host, port, path prefix, and query. Any other path, including one with a
trailing slash such as `/v1/traces/`, exports traces only. Endpoint environment
variables, including the per-signal `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`,
`OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`, and `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, are
ignored; only the header variables are read.

A plain `http` loopback collector is reached directly when a proxy is configured, such
as with `HTTP_PROXY`, and a redirect from it to another host is not followed; every
other collector follows the proxy settings of the environment.

At startup, `agentty run` states the routes once on standard error, leaving its standard
output unchanged:

```text
Telemetry: exporting traces, metrics and logs to https://collector.example/v1/…
Telemetry: exporting traces only to https://collector.example/otlp; logs and metrics need an endpoint ending in /v1/traces
```

The line shows only the scheme, host, port, and path, never a query string or header.
The terminal UI shows nothing when every signal is exported; otherwise its status bar
warns for the whole launch, such as
`Telemetry: logs and metrics are not being exported (endpoint must end in /v1/traces)`,
shortened to `Telemetry: traces only` when it does not fit and dropped before an export
failure notice or the help hint. A signal that is never exported records no export
failure.

## Export Failures

OTLP export never changes a session's result. Failures are shown while Agentty runs: the
first time the collector does not accept a signal for a reason, `agentty run` prints a
line to standard error, leaving its standard output unchanged. Each signal and reason is
shown once:

```text
Telemetry: logs are not being exported (HTTP 404)
```

The terminal UI shows one status-bar notice for all failures, grouping signals by
reason, such as `Telemetry: logs (HTTP 404), traces (timeout) are not being exported`.
When that does not fit beside the help hint, it shortens to a count, such as
`Telemetry: 3 export failures`.

On exit, Agentty also prints one line to standard error that names each signal, the
reason, and how often it happened:

```text
OTLP export failed: logs (HTTP 404) ×3, traces (timeout) ×1; some traces, metrics, or usage events may be missing.
```

| Reason              | Meaning                                                         |
| ------------------- | --------------------------------------------------------------- |
| `HTTP <status>`     | The collector answered with that status                         |
| `timeout`           | The collector did not answer within two seconds                 |
| `connection failed` | The collector could not be reached                              |
| `partial success`   | The collector rejected part of a request, with the count if any |
| `other`             | Another exporter failure, such as a dropped batch               |

For example, `logs (HTTP 404)` means the collector has no logs pipeline, and `HTTP 401`
usually means a missing authentication header. `other SDK warnings` counts exporter
warnings that belong to no signal. Neither line contains the endpoint, headers, or
response bodies.

## Session Traces

Session traces are separate from PostHog analytics and disabled by default. Pass a
complete OTLP HTTP/protobuf traces endpoint to enable them, including in debug builds:

```sh
agentty --otlp-endpoint http://localhost:4318/v1/traces
```

Agentty uses the URL as given, and endpoint environment variables cannot enable tracing.
For authenticated endpoints, set `OTEL_EXPORTER_OTLP_TRACES_HEADERS`, falling back to
`OTEL_EXPORTER_OTLP_HEADERS`.

When the traces URL ends in `/v1/traces`, Agentty also exports content-free Harness
request metrics, such as `gen_ai.client.operation.duration` and
`gen_ai.client.token.usage`, to the sibling `/v1/metrics` URL, authenticated with
`OTEL_EXPORTER_OTLP_METRICS_HEADERS` or `OTEL_EXPORTER_OTLP_HEADERS`.

Each turn has its own trace, correlated by session and operation identifiers. Spans
cover queue and capacity waits (`agentty.queue.wait_ms` on the root span), workspace and
context preparation, agent attempts, response validation, persistence, and
post-processing. Utility calls record their `agentty.purpose`, such as `commit message`.
Provider operations appear beneath `agent.attempt`:

| Provider    | Operations exposed                                              |
| ----------- | --------------------------------------------------------------- |
| Codex       | Tools, responses, reasoning, compaction, subagents              |
| Claude      | Tools, subagents                                                |
| Antigravity | Tools, responses, reasoning, compaction, checkpoints, subagents |
| Harness     | Turns, model requests with token usage, tools                   |

Provider operations depend on the CLI version and are not necessarily individual model
requests. `agentty.timing.source` is `lifecycle` for paired events, `provider` for
intervals reconstructed from a reported duration, or `completion` for observations
without a start. Harness `invoke_agent`, `chat <model>`, and `execute_tool <tool>` spans
nest beneath `agent.run` and time each model request exactly. A `bash` tool span carries
`process.exit.code` and, when the command ended in a pipeline, each stage's status as
the integer array `agentty.tool.exit_code.pipeline`. A nonzero exit is not marked as an
error, since commands such as `grep` exit nonzero as an ordinary answer.

Usage appears on these spans; any figure a backend does not report is left out, never
exported as zero:

- `session.turn`, `agent.run`, and `utility.run` carry the totals: the
  `gen_ai.usage.input_tokens`, `output_tokens`, `cache_read.input_tokens`,
  `cache_creation.input_tokens`, and `reasoning.output_tokens` counts,
  `agentty.usage.requests` and `agentty.usage.unreported_requests`, and
  `agentty.context.peak_tokens`.
- Harness `chat <model>` spans and app-server `agent.attempt` spans carry
  `gen_ai.usage.cache_creation.input_tokens`, `agentty.context.input_tokens`, and
  `agentty.context.window_tokens` for each request or attempt.
- Each of these spans carries the estimated cost only when every model involved has a
  known price. Metered usage reports its charge as `agentty.usage.cost.micro_usd`, with
  `agentty.usage.cost.basis` (`list`, `host`, `agent_reported`, `endpoint_reported`, or
  `mixed`) and `agentty.usage.cost.upper_bound`, which is `true` when cache reads were
  priced at the input price. Subscription usage reports what it would cost at API prices
  under `agentty.usage.api_equivalent.*` instead, with the plan `login` when known; the
  two are never summed. A harness `chat <model>` span carries the cost of a metered
  model's request or the cost its endpoint reported, and none for a plan-billed model.

Metrics add the `agentty.usage.cost` counter (`{micro_usd}`, by `gen_ai.request.model`,
`agentty.usage.cost.basis`, and `agentty.usage.cost.upper_bound`), whose API equivalents
count under the basis `api_equivalent`, and the `agentty.usage.cache_tokens` counter (by
model and `agentty.cache.op`, `read` or `write`). `gen_ai.client.token.usage` keeps only
the `input` and `output` token types. Costs are estimates; the provider bill is
authoritative. PostHog usage events never include token counts or costs.

Git and forge CLI work inside a traced workflow appears as content-free spans:

- `git.command`: one per Git subprocess, with an allowlisted `git.subcommand` (others
  are `other`), `process.exit.code`, `agentty.timed_out`, and `agentty.output.bytes`.
- `git.commit.attempt`: `agentty.git.commit.result` is `committed`, `hook_modified`,
  `nothing_to_commit`, or `failed`; only `failed` marks the attempt failed.
- `forge.command`: one per `gh` or `glab` subprocess, with `agentty.forge.kind`, the
  client `agentty.forge.operation`, `process.exit.code`, and `agentty.timed_out`. The
  authentication check before each client call nests its command in `forge.auth_check`.

Nonzero exits complete their command span; spawn failures and timeouts fail it with
`error.type` `not_found`, `spawn`, or `timeout`. Arguments, branch names, commit
messages, paths, and command output are never exported.

The trace resource carries the installation ID as `user.id`. By default, traces contain
execution identifiers, provider and model selections, token counts, outcomes, tool
names, call identifiers, executable basenames, exit codes, and output byte counts, but
no command arguments, tool output, or project paths. Tool spans repeat the run's
`agentty.harness`, `agentty.session.id`, `agentty.purpose`, `agentty.run.id`, and
`gen_ai.request.model` attributes for grouping.

Separate traces cover startup (`app.startup`), each background remote-status pass
(`sync.refresh`), manual project sync (`project.sync_main`), and foreground cycles that
take at least 50 ms between waking and drawing (`ui.slow_cycle`), with per-phase
durations to help diagnose unresponsive frames.

Add `--otlp-capture-content` to also export tool commands, arguments, and results as
previews of at most 4 KiB per attribute, keeping their beginning and end. Oversized
structured values use `agentty.tool.input.preview` and `agentty.tool.output.preview`
instead of `gen_ai.tool.call.arguments` and `gen_ai.tool.call.result`. Values with
common credential markers or URL credentials become `[REDACTED]`, but other secrets and
project paths may still appear, so enable this only for a receiver you trust. Prompts,
transcripts, reasoning, and subagent prompts are never exported.

Content previews cover Codex command, MCP, and dynamic-tool items and Claude tool
messages; Antigravity exports tool identities only. Codex command executions and file
changes report `gen_ai.tool.name` as `command_execution` and `file_change`; patches are
never captured. Export is asynchronous and best effort, so a full queue or unavailable
receiver may lose spans. Agentty prints a diagnostic summary after restoring the
terminal and waits at most three seconds for the final flush.
