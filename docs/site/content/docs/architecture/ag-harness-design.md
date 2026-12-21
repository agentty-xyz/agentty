+++
title = "Agentty Harness Design"
description = "Model loop, durable sessions, and repository policy."
weight = 6
+++

`ag-harness` is the base layer between an application and an LLM. It is Rust-native,
app-facing, and lightweight: an agent loop, three built-in tools selected by `ToolSet`,
durable sessions, and content-free lifecycle events. Product decisions stay in the
application. Agentty runs it as the `AgentKind::Harness` backend, following the
[Execution](@/docs/core-components/execution-components/execution-boundary.md) boundary.

This page describes the design and its boundaries. `crates/ag-harness/README.md`
introduces construction and usage, `crates/ag-harness/docs/guide.md` covers the full
integration contract, and module documentation holds thresholds and algorithms.

<!-- more -->

```mermaid
flowchart LR
    App["Application"] --> H["Harness"]
    H --> R["ag-router"]
    R --> M["Model provider"]
    H --> T["Repository tools"]
    H --> S["Session store"]
```

## Core features

- **Open tool handlers** — every tool is a `ToolHandler` in an ordered, name-unique
  `ToolSet`; the built-in `read`, `write` (git-style patches), and sandboxed `bash` are
  handlers bound to the turn's repository and journal.
- **Deny-by-default tools** — a turn offers exactly the handlers of its set, and a
  harness offers none until the host gives it one.
- **Host approvals** — an optional `ApprovalHandler` decides every call that changes
  state, within a bounded decision timeout.
- **Validated output** — every turn has an `OutputMode`: `OutputMode::Json` validated
  against a caller-supplied schema, or `OutputMode::Text` as bounded plain text on
  models that support it.
- **Durable sessions** — SQLite by default, or a memory store for one process.
- **Provider-neutral models** — built-in Muse, Kimi, Qwen, DeepSeek, Z.ai GLM, MiniMax,
  Tencent Hy, Gemini, OpenAI, ChatGPT-plan, Claude, and generic OpenAI-compatible
  clients use `ag-router` behind the object-safe `Model` trait.
- **Typed lifecycle events** — content-free turn, model, and tool observations.

## Crates

```text
crates/
├── ag-router        # structured chat routing + provider transports
└── ag-harness       # library + standalone ag-harness-sandbox helper binary
apps/
└── ag-harness-cli   # interactive terminal host and unstable stdio protocol server
clients/
└── python           # async Python client of that protocol, with client-run tools
```

`ag-harness` gates its optional backends behind additive Cargo features, all on by
default: `sqlite`, `native-sandbox`, `otel`, and one per provider family
(`providers-openai`, `providers-compat`, `providers-anthropic`). The core without
default features keeps the memory store, the `Model` boundary, and host-selected
executors; a provider whose family is off fails before reading credentials. CI covers
the core and each provider family on their own, and dependents enable the features they
use explicitly. `ag-router` stays unsplit: it compiles every provider transport either
way.

## Public boundary

- `Harness` owns the model and its required `ContextBudget`, validated repository,
  configured defaults, lifecycle observers, and the selected session store. It is a
  `Clone + Send + Sync` handle, so clones share one SQLite pool and calibration;
  `Harness::builder` validates at `build`, and storage opens on first session use.
- `Session` is the only multi-turn abstraction; `run_once` executes a stateless turn.
  Transcripts reuse the live `event::Item` shape, and `SqliteStore::transcript` reads
  them without a model for read-only hosts. `Harness::fork` copies a session's settled
  turns atomically into a new session, which gets its own prompt-cache key; the source
  is never changed. Durable and stateless turns can be awaited or started for a
  `TurnControl`.
- `TurnOptions` fixes the output mode, `ToolSet`, and optional `ComparisonBase` for one
  execution. Explicit options replace defaults; they are never merged. The engine binds
  each built-in in the set to the turn's repository and dispatches every call by name to
  the turn's handler; read repeats, deferrals, and malformed or unavailable calls are
  answered before any handler runs.
- `Model` is the object-safe provider boundary. `ModelRegistry` resolves built-in or
  injected models by stable host keys; each registration's `ModelProfile` declares its
  context window and estimator parameters. Hosts own per-model values; the harness holds
  none. A `ModelCatalog` entry records the same identity as an equal manual
  registration, so durable sessions resume across both.
- `BashExecutor` (command execution) accepts host implementations. `SessionStore` is
  sealed: the memory and SQLite stores expose atomic record operations internally, and
  the harness applies admission rules.
- The public surface is pinned by `cargo public-api` snapshots of `ag-harness` and
  `ag-router` under `crates/<crate>/public-api.txt`, which the `public-api` hook checks.
  Embedder-facing enums and crate-built records are `#[non_exhaustive]`; `ag-router`
  types appear only where `ag-harness` re-exports them.

## Agent loop

A turn continues until the model responds without requesting a tool, and that terminal
response must satisfy the turn's output mode: the caller's schema, or bounded plain
text. There is no tool-call limit: cancellation and the required `ContextBudget` bound a
turn.

Optional `RunLimits` and a shared `BudgetLedger` bound a run's requests, tokens, cost,
tool calls, and wall clock. Both are checked before work starts, so a stopped or refused
turn never begins work beyond its limit, and the session continues normally. Limits are
never stored in snapshots or session defaults; the guide holds their semantics.

```mermaid
flowchart TD
    Prompt["Receive prompt"] --> Pending["Persist running turn"]
    Pending --> Model["Call model"]
    Model --> Tool{"Tool requested?"}
    Tool -->|yes| Execute["Persist call, run tool, persist result"]
    Execute --> Model
    Model -->|cut off| Continue["Persist partial, ask to continue"]
    Continue --> Model
    Tool -->|no| Complete["Persist output, complete turn"]
    Model -->|error| Failed["Persist failed turn"]
```

Each finished model response and tool result is persisted before the loop continues, so
a stopped turn keeps everything it already did.

### Context fitting

Before every model request, the engine fits the request to the budget without a model
call. Fitting works on a copy: canonical messages, the journal, and replayed history
keep the original content.

- **Append-only requests.** A request within budget is the previous request plus new
  messages, so provider prompt caches reuse the shared prefix. An over-budget request is
  reduced deeply, so several later rounds append again before the next reduction. A
  reduced message is never rewritten twice.
- **Reduction order.** The least valuable content goes first: results that later calls
  superseded, oversized results, older results as tool-aware notices, then older
  reasoning and patches. Recent rounds are kept longest. Only when clearing is not
  enough are the oldest turns and tool rounds dropped whole, with a bounded note listing
  what they covered. If nothing fits, the turn fails with a typed error.
- **Optional round summaries.** With `ContextSummaryPolicy::Enabled`, earlier tool
  rounds can instead be summarized by a model request that becomes a note in sent copies
  only. Summaries are disabled by default.
- **Bounded reads.** Every `read` result is bounded as it runs against the request it
  joins, and states the window it shows and how to fetch the next page.
- **Repetition guards.** An identical `read` whose result is still shown whole is
  answered with a short note. Repeated identical calls, and calls that fetch again
  results that fitting removed, first receive request-only feedback and eventually fail
  the turn with `TurnError::RepeatedToolCalls` or `TurnError::RemovedResultsRefetched`;
  calls to tools the turn does not offer share one repetition key. An applied `write`
  restarts the counts. The guards bound repeated work, not a turn's length or duration:
  a turn that reaches a new result for each refetch is never stopped.

### Estimation and overflow

Request weight is estimated from payload bytes with per-model parameters, then
calibrated from provider-reported usage as an upper envelope, so later requests fit the
real window more closely. When a provider rejects a request as exceeding its context
window, the engine lowers a persistent cap and refits and resends the request a bounded
number of times before failing with `ModelErrorType::ContextOverflow`. Calibration and
the cap reset on `switch_model` or estimator replacement. `TurnReport` and
`ModelRequestActivity` report reductions, estimates, and resends.

## Sessions

- The selected store is canonical. Every request replays projected history; providers
  never hold conversation state. Tool calls are stored and replayed with the argument
  keys, key order, and values the model sent, and a call whose provider reuses an
  identifier the session already holds is recorded under a numbered suffix, so each
  result pairs with one call.
- One active turn per session. Renewable leases fence concurrent processes; expired
  leases mark turns `interrupted`.
- Failed and interrupted turns re-enter model context with what they recorded and a
  closing stop note, never as completed history.
- A stopped turn stores the `ErrorKind` its run reported, so transcripts, host-turn
  recovery, and the stop note read the same classification as the live run. The
  telemetry label `TurnErrorType` is never stored.
- Reservation and model switching run in one store-owned atomic section. Within one
  process, a single reservation lifecycle owns admission, lease renewal, finalization,
  and recovery of abandoned owners.
- A session stores a default output mode: `OutputMode::Json` with its schema, or
  `OutputMode::Text`, stored as no schema. A run or turn may select another mode without
  changing it.
- Per-turn host instructions follow the turn's input, after the system prompt and
  replayed history, so they never change the cached prompt prefix. They are journaled
  with the turn and sent with each of its requests, but later turns replay it without
  them, so they never steer another turn.
- Every durable turn records its usage and cost as it goes, so stopped turns keep what
  they used and forks copy it. Turns stored before usage was recorded take unpriced
  usage from a stored host-request outcome, or else count as unknown, never as zero.
- Each turn records its effective options, comparison identity, and model provenance
  before execution. Write and command intents persist before their effects.
- `host_id`/`recover` bind host-assigned request IDs to a fingerprint of the effective
  request, so matching retries of a turn or a durable run return recorded outcomes
  instead of executing again.
- `switch_model` selects another registration for an idle session. It refuses only
  history the target cannot replay (tools or images it lacks); stored turns stay native,
  and requests replay another reasoning family's reasoning as bounded `[harness]` notes,
  so switching back restores it. `compact` publishes a schema-validated summary
  checkpoint that replays ahead of the remaining recent turns.
- Compaction checkpoints and in-turn round summaries run on the summary model: a
  selector the host sets, a catalog entry it names, or by default a cheap
  structured-output model of the session model's provider, else the session model. Only
  the session model continues a turn's cached prefix. A summary request is priced,
  budgeted, concurrency-limited, and counted like any other request of the run, and
  checkpoint provenance, lifecycle events, run events, and reports attribute it to the
  model that answered.
- History replays through a sticky `HistoryProjection` that omits, abbreviates, or
  elides older turns only when they outgrow the byte or budget limits. Boundaries only
  advance, so the next turn's first request usually repeats the previous request's
  prefix. Each `TurnReport` carries a `HistoryActivity` describing what was replayed.
- `ContextPolicy` decides what happens before history would be re-projected. `Evict`,
  the default, re-projects without a model call. `AutoCompact` runs `compact` on the
  summary model after admission and before the turn's first request, under the turn's
  lease and cancellable, when history no checkpoint covers outgrows the share of the
  budget left for it or replayed history already leaves out turns no checkpoint covers.
  A failed compaction keeps the previous checkpoint, the turn evicts as before, and the
  session backs off for a growing number of turns, which the store keeps with the
  session. Compaction requests reserve from the run's budget ledger and leave the turn
  room to answer; the ledger refusing a request, the wall-clock limit, or a store
  failure fails the turn instead. They lead its `TurnReport` as `Compaction` requests,
  and a streamed run emits `Compacted` after their `ModelRequestCompleted` events.

## Cancellation and settlement

Started turns separate the caller's future from the turn's fate. `TurnControl` cancels
promptly; `settled()` waits for persistence cleanup, filesystem replacements, and
command cleanup, reporting the `SettlementPhase` that failed, and `retry_settlement()`
retries. Retained work survives caller drop, and unresolved effects block new durable
turns. Settlement provides neither rollback nor distributed workspace fencing.

`Session::run` and `Harness::run` wrap the same controlled turn in a `Run`. Its
`RunOutcome` resolves only after settlement, retrying failed cleanup and reporting a
cleanup that still fails beside the run's own result as a retryable `Unsettled`, so
embedders need no `TurnControl`. The outcome sums provider usage over every completed
model request, including those of cancelled and interrupted turns.

`Run::into_parts` attaches an event sink to the turn's control. Delivery is lossless:
the engine numbers an event only once it has a slot, so a dropped engine leaves no
sequence gap, and a full channel holds the turn back. A successful run's committed
`Output` item and `Completed` use slots reserved when the channel was created, so
cancellation resolves a run whose stream is full and unread, and no engine event can
follow `Completed`. Run events carry content. The `LifecycleObserver` stays
content-free: its `ToolCompleted` adds only a command's `CommandExit`, whose exit code
and pipeline statuses `execute_tool` spans report without marking a nonzero exit as an
error.

## Permissions and tools

A turn offers exactly the tools of its `ToolSet`; without a set, it offers none. A call
to a tool the set leaves out, or to a nonexistent tool, is answered with a correctable
`"status": "unavailable"` result that lists the available tools, and the turn continues.
Such a result is never cleared to fit the context window, and a dropped-round note never
names its call, since it did not run.

With an `ApprovalHandler` configured, a call to a tool whose `ToolEffects` are not
`ReadOnly` waits for the handler's `Decision` after its arguments decode and its
`ApprovalRequested` event is emitted; read-only calls never ask, and without a handler
every offered tool runs unasked. The wait is bounded by the harness's approval timeout,
which fails the turn with `ErrorKind::ApprovalTimeout`, so the session's turn lease is
never renewed indefinitely. Cancellation drops the pending decision. `AllowWith`
arguments are validated against the tool's parameters schema before the handler runs,
and the session keeps the model's call. A denial answers the model with a
`"status": "denied"` result carrying the feedback.

Before a call's arguments are decoded, they are repaired only where the tool's
parameters schema leaves one reading. The tool runs with the repaired arguments, while
the session records and replays the model's own; the turn report lists the kinds of
repair made without naming an argument or its value. Undeclared properties are never
dropped, and arguments that still fail are answered with a rejected result that names
the problem and asks for a corrected call. Built-in schemas declare optional fields
without `null` and are sent without the keywords that only constrain values, since no
transport sends tool schemas in strict mode; the harness still repairs and approves
arguments against the full schema.

- `read` — bounded file, list, search, and `show(head)` inspection. A path that matches
  no repository file returns a corrective error instead of an empty result.
- `write` — applies one bounded git-style unified diff atomically. Hunks may be
  relocated only to a unique match; ambiguous or unmatched hunks reject the patch, and
  the result reports every adjusted hunk and the written lines, so the model need not
  read the file again to check it. The tool also accepts the patch forms models trained
  on other harnesses send, including Codex's envelope.
- Comparisons (`diff`, `show(base)`) additionally require a host-pinned `ComparisonBase`
  commit; no base is ever chosen implicitly.
- `bash` — requires an explicit per-turn `BashConfig` naming an executor: the native
  sandbox launcher (Bubblewrap, Landlock, and seccomp on Linux; Seatbelt on macOS), a
  host-supplied `BashExecutor`, or the shipped unsandboxed executor for hosts already
  inside a container or VM. Writes, external and system reads, a temporary directory,
  networking, environment values, and host information require explicit grants, applied
  by path at launch. The workspace repository's Git metadata stays read-only under every
  grant, as in Codex: commands can inspect the repository but cannot stage, commit, or
  move references, and the host commits what they change. `sandbox::run_command` runs
  one host-chosen command under the same configuration outside a turn, so a host can run
  programs that read command-written content, such as Git hooks, inside the sandbox.
  Unsupported policy fails closed on enforcing executors, and a command the native
  sandbox refuses to start returns to the model as a rejected tool call. For coding
  sessions the policy follows Claude Code's and Codex's sandboxes: credential stores
  stay hidden from full-disk reads, writable roots stay out of home and system
  directories since host tools would run what commands plant there, and Unix sockets
  need a per-path grant. A command runs outside the sandbox only when the
  `ApprovalHandler` explicitly decides `Decision::AllowUnsandboxed` after seeing the
  exact command, whether it is an excluded program or one the model asked for with an
  `outside_sandbox_reason`; a plain allow keeps it sandboxed. A sandboxed command whose
  failure reads like an operating-system denial gets an advisory `likely_sandbox_denial`
  flag; it never triggers an unsandboxed rerun by itself. Each executor reports its
  `Enforcement` (none, filesystem, or filesystem and network), and the model-facing
  `bash` description states exactly that, so an unsandboxed command is never presented
  as sandboxed. A pipeline's failing stage is reported as `pipe_status`, display-only
  since the command can forge it. Output is captured within one bounded budget.
- Native sandbox availability — the harness's `Sandbox` choice decides what a native
  configuration does where the sandbox cannot run. By default the turn continues without
  isolation and reports a `SandboxWarning` with the reason and an end-user remedy, on
  its `TurnReport` and as `RunEventKind::SandboxUnavailable` when streamed;
  `IfUnavailable::Refuse` fails it with `ErrorKind::SandboxUnavailable` before it is
  admitted. The helper is the host executable calling `sandbox::dispatch` or the
  standalone `ag-harness-sandbox` binary.

Repository tools receive a validated `Repository` with a trusted Git executable outside
the containing worktree; the library never searches `PATH`.

An experimental `delegate` tool exists beside these, off by default: no `ToolSet` holds
it, and a turn offers it only when its options carry a `Delegation`. A call hands one
question to a child loop in the same process, which runs the turn's model with a task
prompt of its own and only `read`, and answers with a bounded summary and the lines that
support it. The application may name another catalog model of the session model's
provider for children; the harness refuses one of another provider and never picks a
model by itself. The harness checks each quoted line against the worktree, asks the
child for one correction when a quote does not match, and returns the answer as the tool
result marked `verified`, `unverified`, or `not_found`. The child's requests are
recorded and charged under the turn that started it, and it is cancelled with that turn.
It is the first step of the
[subagent experiment](#proposed-experiment-subagents-in-one-runtime); the rest of that
proposal is not built.

### Instruction files

A host opts in with `InstructionFiles`. Codex's startup loading and Claude Code's
subfolder loading are combined:

- When a session is created, its stored system prompt gains the host's optional global
  file and the repository root's `AGENTS.md`, or `CLAUDE.md` when there is none,
  together cut to a bounded size. Resumes reuse that text, so edits reach only new
  sessions; a one-shot turn reads the files for its own request.
- A folder below the root contributes its file, cut to a bounded size, to the
  `instruction_files` key of the next successful file `read` or `write` in that folder
  or below. A result the request still carries marks that folder's file as shown. Once
  context reduction clears that result, the next file call there attaches the file
  again. A result the round's share cannot hold with its files goes without them, so a
  later call attaches them.
- Files are read through the `FileSystem` boundary. A symlink is followed only to a
  target inside the repository root.

## Provider transport

`ag-router` owns the built-in Chat Completions, `OpenAI` Responses, and Anthropic
Messages transports, provider wire policies, and local JSON Schema validation. Every
request names a `provider/model` and, unless the turn asks for plain text, a
`JsonSchemaFormat`; structured terminal output is validated JSON, while function calls
return to the harness for execution. The harness keeps tool permissions, sessions,
lifecycle events, and telemetry. The router streams every protocol's deltas to an
observer but has no automatic provider fallback.

Providers are data, not code. A `ProviderSpec` names its `WireProtocol`, base URL,
authentication, extra headers and query parameters, and request policy: structured
output, reasoning mapping, output bound, image input, prompt cache key, and overflow
markers. Hosts pass resolved keys; the harness never reads the environment for a
specification. The built-in providers are presets of the same type, and per-protocol
conformance suites pin their requests byte for byte with golden fixtures. The router's
transport follows no redirect, so authentication and extra headers stay with the
configured host. `ag-harness` wraps the type as `provider::ProviderSpec`, served by
`ModelClient::from_spec`, with presets behind `providers-openai`, `providers-compat`,
and `providers-anthropic`. Each specification also carries a `ReasoningFamily`, which
decides whose recorded reasoning a model replays natively after a model switch.
Provider-specific reasoning payloads, such as a Chat Completions thought signature or
OpenRouter's `reasoning_details`, are stored with the call and replay only to the
specification, model, and server that returned them. Context fitting never shrinks them,
since the provider requires them back unchanged.

- **`openai`** uses the stateless Responses API, so the harness still owns history.
  Encrypted reasoning items are stored with the response and replayed verbatim; run
  events and transcripts show only their summary text, and nothing when it is empty.
- **`chatgpt`** sends the same requests billed to the user's ChatGPT plan through
  OpenAI's documented "Sign in with ChatGPT" route, with its own sign-in and refreshed
  bearer credential. Plan sessions record a distinct provider, so resuming one never
  moves it to paid API usage.
- **`openai-compatible`** serves local and self-hosted models (Ollama, llama.cpp, LM
  Studio, vLLM) under one conservative Chat Completions policy. Because such servers may
  silently truncate input, the host asks the server for its running context window
  through `LocalServer` before declaring the model's profile.
- The provider catalog declares each hosted model's list prices and capabilities. Runs
  price each request in integer micro-USD; a model without prices reports no cost rather
  than a guess, except where a specification opts in to the cost its endpoint reports
  (`ProviderSpec::with_reported_cost`, on only for `openai-compatible`). The optional
  `ModelCatalog` maps open roles, such as smart or cheap, to ordered candidate models
  and resolves a selector to a model and its request budget; choosing a model for a task
  stays the host's decision.

Durable sessions send a stable prompt-cache key where the provider policy enables it.
Requests have bounded timeouts and retry under each provider specification's
`RetryPolicy` for transient failures, with jittered backoff and a capped `Retry-After`;
a spent quota, a timed-out request, and a stream that drops after it delivered output
are not retried. A retried response is discarded before anything of it is journaled or
run, and its reported usage is charged to the request. Waiting out a rate limit is
bounded in total. The router's transport reports each retry before waiting, so a
streamed run emits it as `Retrying`; cancelling the run drops the request future and its
wait. Attempts, waits, and time to first output travel in the completion metadata, and
`ModelRequestActivity` reports them. Built-in clients stream every protocol's deltas
into reasoning, message, and tool-call items as `ItemDelta` events under the stream's
lossless backpressure, and the engine completes those same items after the response. The
harness `ErrorKind`, exposed through `RunError` and `HarnessError`, maps failures to
`RateLimited`, `Overloaded`, `QuotaExceeded`, `Auth`, and `InvalidRequest` with a
retryable flag and the capped `Retry-After`. Provider context-overflow rejections map to
`ErrorClass::ContextOverflow` so the engine can refit. Invalid final output is
re-requested a bounded number of times with request-only feedback, and tool calls with
undecodable arguments are answered with a rejected result instead of failing the
response. Diagnostics never include model content.

## Input and output

- `TurnInput` carries ordered, bounded text and image blocks.
- Image support is opt-in per model and validated before any provider request.
- Every turn has an `OutputMode`: `OutputMode::Json` with an `OutputSchema`, which the
  harness validates locally and never relaxes to unstructured text, or
  `OutputMode::Text` on a model that supports text output. Any other model fails the
  turn with `ModelError::UnsupportedOutputMode`.
- Claude models state the schema in the prompt rather than constraining decoding, which
  can loop inside long JSON strings. The router stops any streamed answer that starts
  repeating itself. Rejected answers get a bounded number of corrections; a model with a
  fallback structured-output mode then gets one last attempt in it, or switches at once
  when a constrained answer repeated itself, and the turn report records each request's
  mode and the switch. OpenAI-compatible models fall back, on a turn that offers tools,
  to a `final_output` tool whose arguments are the answer.
- Validation forgives weak models without weakening the schema: leading `<think>`
  reasoning is dropped, and under a schema requiring only `answer` a plain-text reply
  stands as that answer.
- A response cut off at its output-token limit, or an Anthropic paused turn, is a
  truncated response rather than a failure. The engine journals its partial answer and
  asks the model to finish in smaller pieces, and answers each cut-off tool call with an
  error result instead of running it. After repeated truncated responses, the next
  completes the turn with its partial answer as `RunOutput::Incomplete`, which skips
  schema validation and is flagged in the turn report. The report counts the responses
  cut off inside a tool call as `truncated_tool_call_responses`, apart from
  `malformed_tool_calls`, so an output limit that is too small is told apart from a
  model that writes invalid arguments.
- A response that finishes with neither an answer nor a tool call is asked again, with
  the turn's history kept and its usage recorded, before it fails the turn.

## Observability

Lifecycle observers receive content-free turn, model-request, and tool events; the host
chooses exporters. `LifecycleMetrics` and `LifecycleTraceObserver` project the stream to
OpenTelemetry without storing prompts or tool output. Each owns one instance of the same
correlator, which resolves events to their open turn and tool call and forgets both when
they end, so the two projections cannot disagree about which call an event belongs to.
Turns run under the caller's OpenTelemetry context, so harness spans nest under the
host's span.

## Stdio protocol (unstable)

`ag-harness serve` exposes sessions and runs to non-Rust hosts as JSON-RPC 2.0 over
standard input and output, one JSON message per line. The protocol is unstable: its
methods and wire types may change in any release.

- `initialize` is the handshake: it reports the protocol version, which every
  incompatible change raises, so an outdated client fails loudly instead of misreading
  messages. Every other method except `shutdown` fails until a client sends it.
- The Rust API stays the source of truth. Requests map to `Harness::session`,
  `Harness::resume`, `Session::run`, `CancelToken::cancel`, `Session::transcript`, and
  `Session::usage`; models come from the environment's `ModelCatalog` by role or ID, or
  as an uncataloged `provider/model`.
- `run/start` answers with the run ID from `EventStream::run_id` before any of the run's
  events. Each `RunEvent` is forwarded unchanged as one `run/event` notification, ending
  with `Completed`, which carries the run's usage, cost, and failure.
- Runs execute on their own tasks, so several sessions and runs can be in flight. Their
  events reach one writer through a bounded channel, so lines never interleave and a
  slow reader holds runs back instead of dropping events.
- Failures become JSON-RPC errors without stopping the server; harness failures carry
  the `ErrorKind` name and retry flag as `data`.
- The server offers built-in tools only when started with a repository: `read`, plus
  `write` when writes are allowed. Clients may declare their own tools per session or
  run; each becomes a `ToolHandler` after the built-ins in the run's `ToolSet`.
- Approvals and client tool calls are server-to-client requests that follow the run's
  `ApprovalRequested` and `ToolCallRequested` events, matched to the waiting run by
  request `id`. The harness's approval timeout fails a run whose approval never arrives,
  while a tool call waits until its run ends.
- `shutdown` and the end of input cancel runs in flight and wait for their `Completed`
  events before exiting.

`apps/ag-harness-cli/schema/serve_protocol.json` is the generated schema of every
message, printed by `serve --print-schema`; each method's result is a closed object
named in `x-method-results`, each server request's answer in `x-server-request-results`,
and a unit test fails when the file is stale.

## Agentty integration

`AgentKind::Harness` runs in process through `ag-agent`. `/model` always lists it;
sessions start on a harness model only once its provider is configured.

- A native transport beside the CLI and app-server transports provides a durable
  `AgentChannel` and the one-shot path. The harness session shares the Agentty session
  ID and is canonical; a missing database restarts from Agentty's replay transcript.
- `ReadOnly` maps to `read`. Edit modes add `write` and `bash`, which inherits Agentty's
  environment without provider credential and endpoint variables.
- `bash` runs in the native sandbox with Agentty's grants: full-disk reads, writes to
  the worktree and the session's own temporary directory, which holds the tool caches,
  and network; no Unix sockets and no Git writes: Agentty's auto-commit after each turn
  is the only committer. The harness data root, Agentty's database and pasted images,
  and the ChatGPT sign-in are hidden, and credential-like variables are withheld. The
  `agentty` executable calls `ag_worker::dispatch_sandbox_helper`, which wraps the
  harness's `sandbox::dispatch`, first in `main`, so it is its own sandbox helper. Where
  the sandbox cannot run, session commands run unsandboxed and each turn reports
  `SandboxUnavailable`; utility prompts refuse instead. `ag-git` runs Git with
  `GIT_NO_REPLACE_OBJECTS` and without grafts. Agentty commits and publishes nothing
  after a Harness turn that moves its base branch; a session turn keeps its response,
  which the harness history already holds, and other turns fail.
- Harnesses read
  [instruction files](@/docs/architecture/ag-harness-design.md#instruction-files), with
  the global `AGENTS.md` in the Agentty data root.
- Agentty registers each metered model with the provider catalog's list prices, so the
  harness prices its requests: request events, `chat` spans, and stored turn usage carry
  the cost Agentty's usage shows. ChatGPT plan models and locally served models are
  registered without prices; Agentty shows a plan model's API equivalent from its API
  twin's list prices. Agentty sets no budget ledger, so prices limit nothing.
- Each session's database lives under the Agentty data root, outside the session
  worktree; session deletion removes it.
- Session turns compact automatically, as
  [Context Compaction](@/docs/core-components/execution-components/harness.md#context-compaction)
  describes.
- A turn returns to Agentty only after `TurnControl::settled`, so Agentty commits a
  settled worktree.
- Each session turn runs under a host request ID: the ID of the Agentty operation that
  submits it and the turn's position in that operation. A turn sent again under the same
  ID gets the recorded answer with no model request while it is the session's newest
  turn; a failed, interrupted, or changed turn runs again as the operation's next
  attempt. [Runtime Flow](@/docs/architecture/runtime-flow.md) describes the operation
  side. Utility runs keep no session and carry no ID.
- Session chat turns, task agents, and graph nodes pin the `ComparisonBase` to the
  session's base commit, so `read` diffs show only the session's changes, as
  [Comparison Base](@/docs/core-components/execution-components/harness.md#comparison-base)
  describes. Rebase-assist and utility runs carry no base.
- Deterministic `FeatureTest` coverage uses a scripted provider.

## Next iterations

### Proposed: Agentty as the meta-harness

Not decided or shipped. Agentty would act as the meta-harness: it picks the worker (a
vendor CLI or `ag-harness`) and model for each task, plans and runs execution graphs,
isolates workspaces, shares budgets, merges and reviews results, and owns telemetry and
evaluation across workers. `ag-harness` stays the lightweight model runtime: one agent
loop for one model, with context fitting, tools, permissions, sandboxing, sessions,
provider transports, model profiles, and structured output. Work that needs more than
one model conversation belongs to Agentty.

Open decisions; **(recommended)** marks the suggested option:

- **Delegation requested by a native turn.**
  - **(recommended)** Host-provided tools: `ag-harness` forwards a delegation call to
    the host, which runs it as a graph node on any worker and returns the result.
  - Built-in subagents inside `ag-harness`. The
    [subagent experiment](@/docs/architecture/ag-harness-design.md#proposed-experiment-subagents-in-one-runtime)
    measures this option for read-only work before the decision is made.
  - No model-requested delegation; only graphs the host plans.
- **Worker contract.**
  - **(recommended)** One contract for vendor CLIs and `ag-harness`: a task in, a
    schema-validated result out, plus events, usage, and cancellation.
  - Separate adapters per worker, as today.
- **Per-model knowledge.**
  - **(recommended)** How to run a model (window, estimator, prompt variant, edit
    format, reasoning replay, cache hints) lives in `ag-harness` model profiles from one
    source; which model suits a task is Agentty's choice.
  - Both live in Agentty.
- **What passes between graph nodes.**
  - **(recommended)** Schema-validated outputs and artifacts such as diffs.
  - Full transcripts.
- **Evaluation.**
  - **(recommended)** Agentty compares workers and models, offline first; live runs only
    against a local model.
  - Evaluation stays inside the `ag-harness` benchmark.

### Proposed experiment: subagents in one runtime

Not decided or shipped. An experiment, off by default, to learn whether a turn that
delegates read-only work to a subagent in the same runtime spends fewer tokens and less
time than a turn that does the work itself.

The case to measure first is code search. A turn that searches a repository keeps every
search result in its history and sends that history again with each later request, so a
search-heavy turn carries every result in its context and pays for it again, at the
cached price, with each request. A subagent searches in a context of its own and hands
back only its conclusion.

The second case is reading one large file or document in the worktree for a few facts.
The parent would pay to write the whole text into its context and to carry it from then
on; a child reads it once, on a smaller model at that model's price, and the parent
carries only the answer.

- **Tool.** The model calls one delegation tool with a question. The harness runs a
  child agent loop in the same process, on the same worktree, and returns the child's
  answer as the tool result.
- **Child.** It gets only read-only tools: the turn's `read`, whose comparisons keep
  using the host-pinned base, and Git history and blame lookups through a fixed set of
  subcommands. It runs no other commands. It gets a short task prompt and a context
  window of its own, not the parent's history. It cannot write, ask the user, or
  delegate again.
- **Answer.** A bounded summary plus locations in worktree files, each a path, a line,
  and the text quoted from that line. The harness checks each quote against the worktree
  before the parent sees the answer. A child whose quotes do not match gets one
  correction; if they still do not match, the answer goes back marked unverified and the
  parent does the search itself.
- **Model.** The child runs on the parent's model unless the application names another.
  The first alternative to measure is a smaller model from the parent's own provider; a
  child never runs on a provider the user did not choose.
- **Caching.** A child's prompt is meant to be identical across children, so provider
  prompt caches can reuse it; see the open question on instruction files.
- **Limits.** A child is bounded by its request count and answer size, not by time. It
  is cancelled with its turn. Calls the model sends together may run at the same time,
  up to a small cap.
- **Records.** Each child's requests, usage, and cost are recorded under the turn that
  started it and count toward that turn's totals. Events name the child, so an
  application can show what it is doing.
- **Opt-in.** The tool is offered only when the application enables it for a session, so
  every other session behaves as it does today.

Agentty's live benchmark, which runs real sessions through `agentty run`, compares the
same tasks three ways per model: the tool off, on with the parent's model, and on with a
smaller model. It records input and output tokens of the parent and in total, cost, wall
time, request count, and pass rate, over enough repeated runs to tell a difference from
run-to-run variation. The experiment succeeds if search-heavy tasks cost less in total
without passing less often; it is dropped if the child's own prompt and requests cost
more than they save. A parent's repeated history is mostly read from the provider's
cache at a reduced price, so the saving has to come from the first read of large results
and from a smaller parent context.

Open questions:

- Whether the child reads repository instruction files or only the tool rules. Leaving
  them out keeps its prompt small and its prefix the same for every child, which helps
  provider prompt caching.
- Whether a weaker model searches well enough to be the default child.
- What the experiment means for the delegation decision above: host-provided delegation
  still fits work that needs another worker, another worktree, or writes.

### Proposed experiment: prompt cache across pauses

Not decided or shipped. An experiment to learn how much a long session pays because
provider prompt caches expire or stop matching between its requests, and which policy
costs least.

A request that repeats an earlier request's prefix reads that prefix from the provider's
cache at a fraction of the input price. A cache entry lives for a limited time after the
last request that used it; the first request after that pays to write the whole prefix
again, at more than the plain input price. On the Anthropic Messages API the default
lifetime is five minutes from the start of that last request, every read renews it, and
a one-hour lifetime costs more to write. The harness marks breakpoints with the default
lifetime and never renews an idle session's entry. A long session has many pauses longer
than that: the user reads an answer, a command runs for minutes, a turn waits out a rate
limit, or the user answers a question later.

- **Observe first.** Each model request already reports its input, cache-read, and
  cache-write tokens. The experiment records them per request with the request's start
  time, model, and purpose, and derives the gap since the previous request of the same
  session. No behavior changes.
- **Classify each miss.** A request is a miss when it reads less than the previous
  request with the same model and purpose read and wrote together. A gap longer than the
  cache lifetime makes it an expiry. A shorter gap means the prefix changed. Some causes
  are intended (a context reduction, compaction, a model switch); the rest are defects
  to find: a prompt part that differs between turns, a changed tool set, or more
  appended blocks than the provider looks back over.
- **Relate gap to hit rate.** Cache-read share against gap, per provider and model,
  shows where the lifetime really ends and what share of a session's input cost follows
  a pause. Sessions already stored give a first reading per turn; the per-request record
  gives the exact one.
- **Compare policies.** The default lifetime; a longer lifetime for the stable prefix or
  for the whole conversation; and a keep-alive request that renews an idle session's
  entry without generating output. A keep-alive is model work, so it follows the same
  execution path as every other request, is bounded in count, and stops when the session
  closes. Which policy is cheapest depends on the measured gaps: a longer lifetime pays
  only for pauses between the two lifetimes, and a keep-alive only while its reads cost
  less than the write they avoid.
- **Benchmark.** Agentty's live benchmark gains a follow-up turn after a controlled
  pause, shorter and longer than each lifetime, per policy, and reports the follow-up's
  cache-read share and cost.

The experiment succeeds if a policy lowers the cost of sessions with pauses without
raising the cost of sessions without them; it is dropped if expiry turns out to be a
small share of session cost.

Open questions:

- How other providers' caches behave: lifetime, renewal, and whether a write costs more
  than plain input. The observation step measures this instead of assuming it.
- Whether a keep-alive is acceptable when the user is away: it spends money with no
  visible progress, so it may need a setting and a cap.
- Whether compaction should run before a long pause's first request, since a smaller
  prefix makes the unavoidable write cheaper.

### Proposed: testing without paid model calls

Not decided or shipped, except where an option says so. Options, cheapest first:

- **(recommended)** Scripted and replayed providers for harness mechanics such as prefix
  stability, reductions, and notices: deterministic, free, and safe for CI.
- **(shipped for the harness live checks)** An OpenAI-compatible local provider (Ollama,
  llama.cpp) for live-loop smoke tests on small open models. It checks behavior, not
  model quality, and needs a model that supports tool calls. The manual `ag-harness`
  live checks run it when `AG_LIVE_PROVIDERS` names `local`, skip when no server serves
  the model, and leave out the cases that need a strong model, a large window, or image
  input; `crates/ag-harness/tests/e2e/README.md` lists them.
- Cheaper API models, such as Muse's contributor tier, with a hard spend limit in the
  benchmark.
- Subscription-backed vendor CLIs, such as Codex signed in with ChatGPT, as benchmark
  workers at the Agentty level. A subscription sign-in is not an API key, so it is not
  an `ag-harness` model backend.
