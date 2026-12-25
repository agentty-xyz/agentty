# `ag-harness` guide

The full contract behind the [README](../README.md): limits, edge cases, and every
option. Start with the README; come here when you need the details. The API docs on each
type carry the exact contracts, and the
[design page](https://agentty.xyz/docs/architecture/ag-harness-design/) covers runtime
and persistence boundaries.

## Harness

Every harness needs a `ContextBudget`: the approximate request weight the model's
context window allows, in roughly token-sized units. The builder derives it from the
model's declared `ModelProfile`: built-in `OpenAI`, `ChatGPT`, and Qwen flash models
declare one. For other models, set it with `context_budget`. `build` checks only the
model, the budget, and that a default set holding built-ins has a repository, and
reports a failure as a `HarnessError`; storage opens on first session use. `run_once`
keeps no history. For a conversation, use a session.

A `Harness` is a cheap, `Clone + Send + Sync` handle: clones share one configuration and
one SQLite connection pool, so one harness can serve many concurrent sessions and turns.
Separate harnesses or processes may share a SQLite file, including a new one: opens
create a missing file already in WAL mode and apply pending schema migrations under the
write lock. Each harness waits up to `store::SQLITE_BUSY_TIMEOUT` for another
connection's lock, and as long for a pooled connection, before reporting an error;
connections a host opens to the same file should use it as their busy timeout.
`Harness::new` and `Harness::from_registry` remain available.

## Embedding

Add the crate with `cargo add ag-harness`. [`examples/embed.rs`](../examples/embed.rs)
shows a complete host: one model through `ModelClient::from_spec`, one host tool behind
an approval handler, and the run's event stream. Run it against any OpenAI-compatible
server with
`AG_HARNESS_EXAMPLE_ENDPOINT=http://127.0.0.1:8080/v1 cargo run -p ag-harness --example embed`.

The native Bash sandbox runs each command through a helper executable of the same
`ag-harness` version. Provide it in one of two ways:

- **Your own executable.** Call `ag_harness::sandbox::dispatch()` first in `main`,
  before creating a runtime or threads, and configure Bash with `BashConfig::native`.
  When the harness starts your executable as the helper, `dispatch` runs it and returns
  its exit code, which `main` returns at once; otherwise it returns `None`.

  ```rust,no_run
  fn main() -> std::process::ExitCode {
      if let Some(helper) = ag_harness::sandbox::dispatch() {
          return helper;
      }
      // The host program starts here.
      std::process::ExitCode::SUCCESS
  }
  ```

- **The standalone helper.** Install the version matching your `ag-harness` dependency
  with
  `cargo install ag-harness --version <version> --features native-sandbox --bin ag-harness-sandbox`,
  outside every workspace the harness runs commands in, and pass its absolute path to
  `BashConfig::new`. A helper of another version fails its commands.

On Linux the helper runs inside the sandbox, so it needs read access to the shared
libraries it links (`ldd` lists them) as well as Bash's: `with_system_reads` grants the
system directories, and `with_read` anything else. A host executable usually links more
than the standalone helper. Without them the sandbox starts but each command fails
closed. On Linux the sandbox also needs the system Bubblewrap (`apt install bubblewrap`
or `dnf install bubblewrap`) and unprivileged user namespaces; macOS ships Seatbelt.
Where the sandbox cannot run, commands run unsandboxed with a warning unless you choose
otherwise; see [Bash](#bash).

## Sessions

```rust
use std::path::Path;
use std::sync::Arc;

use ag_harness::model::ContextBudget;
use ag_harness::{Harness, Model, OutputSchema, Repository, ToolSet};

async fn review(
    model: Arc<dyn Model>,
    budget: ContextBudget,
    git_executable: &Path,
    schema: OutputSchema,
) -> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::builder()
        .model(model)
        .context_budget(budget)
        .sqlite("harness.db")
        .repository(Repository::new(".", git_executable)?)
        .tools(ToolSet::empty().with_read())
        .build()?;

    let mut session = harness
        .session("review-42", schema)
        .system_prompt("Keep the review concise.")
        .create()
        .await?;
    let outcome = session.send("Review the current changes").await?;

    // Later, in the same or another process:
    let mut session = harness.resume("review-42").await?;
    let outcome = session.send("Now focus on error handling").await?;

    Ok(())
}
```

Every request replays finished turns within the context budget and the history byte
limit; the provider never holds conversation state. Unless `max_history_bytes` sets it,
a new session's byte limit is about what the model's declared context window leaves for
history, at most 256 KiB, when the context budget comes from that window; otherwise it
is 256 KiB. Sessions keep their limit on resume and model switches. An older turn may
replay with its tool results, reasoning, and `write` patches replaced by short notices,
or else as its input and final answer, and a turn larger than eight times the byte limit
loads only as its input and final answer. Those forms are sticky: each turn repeats the
history the previous turn sent and appends that turn, so provider prompt caches keep the
prefix, and only history that outgrows a limit is shortened, newest first, to half of
it. Each model response and tool result is stored as soon as it finishes. A failed or
interrupted turn replays what it recorded plus a note naming why it stopped and any
writes or commands whose outcome is unknown; when it does not fit, it replays with its
tool traffic replaced by notices, or else as only its input and note. Sessions run
concurrently, with one active turn per session. The library never picks a database
location for you.

### Transcripts and forks

```rust
use ag_harness::event::{SessionId, TurnIndex};
use ag_harness::{Harness, Session, TurnRange};

async fn retry(harness: &Harness, session: &Session) -> Result<(), Box<dyn std::error::Error>> {
    let turns = session.transcript(TurnRange::Last(5)).await?;
    let retry = harness
        .fork(&SessionId::new("review-42"), TurnIndex::new(1), SessionId::new("review-42b"))
        .await?;

    Ok(())
}
```

`Session::transcript` returns settled turns as serializable `TurnRecord`s: status, the
`ErrorKind` a failed or cancelled turn stopped with (and, for a failed model request,
its attempts and the time it waited between them, when recorded), input, per-run
instructions, the same `event::Item`s live runs emit (tool calls report `answered` or
`unanswered`), the final output, timestamps, and usage and cost. `TurnRange` selects all
turns, the newest N, or an index span, and only those turns are read; history the replay
budget leaves out is still included. `SqliteStore::transcript` reads the same records
from a session database without a harness or model, for display such as a host's
trajectory inspector; like a resume, it may apply migrations and settle turns whose
lease expired. `Session::replayed_range` returns the span of turns the handle replays
ahead of its next input. `Harness::fork` copies a session's settled turns through one
index, with their write, command, and host request records, into a new session that
keeps the source's output mode, system prompt, and model. The fork's own ID gives it its
own prompt-cache key, and the source is unchanged. If the fork cannot be resumed with
the harness's model, it stays stored; resume it with a matching harness.

`Session::usage` sums the tokens and cost of every settled turn into `UsageTotals`. Each
turn records its usage when admitted and as its model requests complete, so failed,
limit-stopped, and interrupted turns keep the usage of their completed requests; a
failed usage write stops the turn. A response cut off at its output-token limit counts
like any completed one, and so does a request that fails with provider-reported usage,
such as a refusal, in the turn's usage, cost, and report; a custom `Model` reports it
with `ModelError::with_metadata`. Turns stored before usage was recorded take unpriced
usage from their stored outcome when run with a host request ID, and otherwise count as
`unknown_turns`, never as zero.

## Custom tools

Every tool is a `ToolHandler`: it returns its `ToolDefinition`, declares its
`ToolEffects`, and answers each call's JSON arguments with a `ToolOutput`. A `ToolSet`
lists handlers in the order the model sees them; names are unique, and `read`, `write`,
and `bash` are reserved for the built-ins.

Implementing `ToolHandler` needs the `async-trait` crate, as implementing `Model` does.

```rust
use std::sync::Arc;

use ag_harness::tool::{
    ToolContext, ToolDefinition, ToolDefinitionError, ToolEffects, ToolError, ToolOutput,
};
use ag_harness::{Harness, Model, ToolHandler, ToolSet};
use serde_json::{Value, json};

struct Clock(ToolDefinition);

impl Clock {
    fn new() -> Result<Self, ToolDefinitionError> {
        ToolDefinition::new("clock", "Read the clock.", json!({"type": "object"})).map(Self)
    }
}

#[async_trait::async_trait]
impl ToolHandler for Clock {
    fn definition(&self) -> ToolDefinition {
        self.0.clone()
    }

    fn effects(&self) -> ToolEffects {
        ToolEffects::ReadOnly
    }

    async fn call(&self, _args: Value, _ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::new(r#"{"time":"12:00"}"#))
    }
}

fn clock_harness(model: Arc<dyn Model>) -> Result<Harness, Box<dyn std::error::Error>> {
    let tools = ToolSet::builder().handler(Arc::new(Clock::new()?)).build()?;

    Ok(Harness::builder().model(model).tools(tools).build()?)
}
```

- `HarnessBuilder::tools` sets the default set, `RunRequest::tools` replaces it for one
  run, and `TurnOptions::with_tools` for one turn; sets never merge, so extend a default
  with `ToolSet::to_builder`. Without a set, a turn offers no tools.
- A turn offers exactly the tools of its set. Select built-ins with
  `ToolSet::builtins()`, `ToolSet::with_read`, `with_write`, and `with_bash`, or the
  builder's `read`, `write`, and `bash`; they need a repository, host handlers do not.
  `with_*` is idempotent and keeps built-ins in their advertised order whatever the call
  order, while the builder rejects a name added twice. The set reads each definition
  once, and only a call naming the tool exactly runs its handler.
- Harness defaults carry no `BashConfig`, so a default set holding `bash`, such as
  `ToolSet::builtins()`, needs `RunRequest::bash` or `TurnOptions::with_bash` on every
  run or turn; for plain defaults, use `ToolSet::empty().with_read().with_write()`.
- `ToolError::rejected` sends feedback to the model and the turn continues, as do
  arguments that are not a JSON object, which also count toward the malformed-response
  limit. A result over 64 KiB is dropped and the model is told the call ran.
  `ToolError::failed` or a panic fails the turn with `ErrorKind::ToolFailed`. Reports
  list host calls as `ToolActivity::Host` with a `HostToolOutcome`.
- Identical host calls with identical results count toward repetition detection, like
  built-in calls: the model is nudged, then the turn stops.
- `ToolContext` names the call, its run, its session (only for a host-created session),
  and the workspace; `ToolContext::cancelled` resolves when the turn is cancelled, which
  also drops the call's future.

### Approvals

`HarnessBuilder::approval` gates every call to a tool whose `ToolEffects` are not
`ReadOnly`, such as the built-in `write` and `bash`, behind your `ApprovalHandler`;
read-only calls never ask. Without a handler, every tool in the set runs unasked.

```rust
use std::sync::Arc;
use std::time::Duration;

use ag_harness::{ApprovalHandler, ApprovalRequest, Decision, Harness, Model, ToolSet};

struct AskTheUser;

#[async_trait::async_trait]
impl ApprovalHandler for AskTheUser {
    async fn decide(&self, request: &ApprovalRequest) -> Decision {
        match request.tool.as_str() {
            "write" => Decision::Allow,
            _ => Decision::Deny { feedback: "not now".into() },
        }
    }
}

// A `bash` call of a program `BashConfig::with_excluded_command` excludes is
// marked `ToolEffects::ExecutesUnsandboxed` and carries its exact argument
// vector in `request.command`. Under `BashConfig::with_unsandboxed_requests`, so
// is any `bash` call with an `outside_sandbox_reason`, whose reason arrives in
// `request.reason`. Only `Decision::AllowUnsandboxed` runs either outside the
// sandbox; `Allow` and `AllowWith` keep it inside.

fn approved_harness(
    model: Arc<dyn Model>,
    tools: ToolSet,
) -> Result<Harness, Box<dyn std::error::Error>> {
    Ok(Harness::builder()
        .model(model)
        .tools(tools)
        .approval(Arc::new(AskTheUser))
        .approval_timeout(Duration::from_secs(60))
        .build()?)
}
```

- A run emits `RunEventKind::ApprovalRequested` for the call, then asks the handler.
- `Allow` runs the call; `AllowWith(arguments)` runs it with replacement arguments that
  must match the tool's parameters schema. The session keeps the model's call, and the
  result gains an `approved_arguments` field so the model knows what ran.
  `Deny { feedback }` answers the model with the feedback and the run continues.
- A run emits `ApprovalRequested` only when its events are streamed; read-only calls are
  never gated, so declare a host tool `Writes` or `Executes` to have it approved.
- A handler that does not decide within `approval_timeout` (five minutes by default)
  fails the run with `ErrorKind::ApprovalTimeout`; the call never runs and the session
  is released for its next turn. Cancelling the run drops the pending decision.
- A harness built another way, such as with `Harness::from_registry`, takes the same
  settings through `Harness::approval` and `Harness::approval_timeout`.

## Turns

`run_once` and `send` run a turn with the defaults. When a turn needs more, call `turn`
and chain what you need before awaiting it:

```rust
use ag_harness::{OutputSchema, Session, ToolSet, TurnOptions};

async fn review(
    session: &mut Session,
    schema: OutputSchema,
) -> Result<(), Box<dyn std::error::Error>> {
    let outcome = session
        .turn("Review against main")
        .options(TurnOptions::from_output(schema).with_tools(ToolSet::empty().with_read()))
        .host_id("request-7")
        .await?;

    Ok(())
}
```

| Need                                    | Chain                                       |
| --------------------------------------- | ------------------------------------------- |
| Different schema or tools               | `.options(TurnOptions::from_output(...))`   |
| Safe retries under a host request ID    | `.host_id(id)`, later `session.recover(id)` |
| Cancellation and settlement observation | `.start()` instead of `.await`              |
| A one-shot turn with explicit options   | `harness.turn(input, options)`              |

- **Options replace defaults for that turn; they never merge.** Session defaults stay
  unchanged.
- **Host IDs make a turn idempotent.** A retry with the same ID and the same effective
  request returns the recorded outcome without calling the model or tools again. This
  requires an `ExecutionIdentity` on the harness (or a registered model).
  `RunRequest::host_id` does the same for `session.run`; `harness.run` stores nothing
  and ignores it.
- **`start()` returns a `ControlledTurn`.** Its `control()` can `cancel()` the turn and
  then wait on `settled()`, independently of the caller's future, until persistence,
  writes, and command cleanup have finished. A failure names its `SettlementPhase`;
  `retry_settlement()` retries persistence and command cleanup.
- **Runs settle before they report.** `session.run(RunRequest)` and
  `harness.run(RunRequest)` return a `Run`; awaiting it yields a `RunOutcome` only after
  persistence, writes, and commands settle (cleanup is retried once). The outcome
  carries `result` (`RunOutput` with `parse::<T>()`, or a `RunError`), `usage` summed
  over every model request the run completed, even when it failed or was cancelled, its
  `cost`, the run's `files_changed` and `commands`, and its `report`. Cleanup that still
  fails is reported in `settlement`, whose `Unsettled::retry()` readmits the session; it
  never replaces `result`. A cloneable `CancelToken` from `run.cancel_token()`, or
  `into_handle()`, cancels it from any task. `harness.run` keeps its single turn in a
  fresh in-memory session and requires `RunRequest::output`.
- **Run options apply to one run.** `RunRequest::output` selects an `OutputMode` (a JSON
  schema, or `Text` for a `RunOutput::Text` answer) over the session's stored default;
  `Harness::session` accepts either as that default. `RunRequest::instructions` adds
  host instructions after the system prompt and replayed history, so the cached prefix
  survives changing them; they are stored with the turn but not replayed to later runs.
  `RunRequest::generation` sends `GenerationParams`, such as `max_output_tokens`, to the
  provider. Without that bound, each request is bounded by the smallest of the model's
  cataloged output limit, the context its prompt leaves, and 32,000 tokens or 30% of the
  output limit, whichever is larger; `ModelClient` sends it to every provider that
  accepts a bound, and other `Model` implementations read it from
  `ModelRequest::sized_output_tokens` and report applying it through
  `Model::applies_output_bound`. A response the bound cuts short, or an Anthropic
  `pause_turn`, arrives as `ModelResponse::Truncated` (a custom `Model` returns a
  `TruncatedResponse`) and continues the turn: a cut-off answer is journaled and
  followed by request-only feedback asking the model to finish in smaller pieces, and
  each cut-off tool call is never run and is answered with an error result saying the
  response used its whole output limit before the call was complete and asking to send
  it again with no other tool call in the same response, with advice to split a large
  diff for a built-in `write` only; text beside cut-off calls is no part of the answer.
  A text answer finishes the ones cut short before it, also across tool rounds between
  them, so the run's text joins them; a join past the response content bound is cut to
  it and ends incomplete. After two such responses in a row, a third ends the run with
  `RunOutput::Incomplete` holding the partial answer (in a JSON run, the raw text of the
  latest one) and `TurnReport::output_incomplete`; `TurnReport::output_continuations`
  counts the continuations. `TurnReport::truncated_tool_call_responses` counts the
  responses cut off inside a tool call, the one that ends the run incomplete included,
  apart from `TurnReport::malformed_tool_calls`. A response that finishes resets the
  count, and a summary request cut short fails like any other failed summary. Text
  output needs a model whose `Model::supports_text_output` holds (`ModelClient` does),
  and a bound must suit the provider (the ChatGPT plan takes none, the OpenAI API at
  least 16); otherwise the run fails with `ErrorKind::Config` before any request.
  Providers that state the schema in a leading prompt message (DeepSeek, Kimi, Qwen,
  Z.ai, Tencent, Gemini, OpenAI-compatible) miss the cached prefix when a run changes
  the output mode.
- **Runs can be bounded.** `RunRequest::limits` takes `RunLimits` for model requests,
  tool calls, input plus output tokens, and wall-clock time; every limit is unset by
  default and none is stored with the session. A run that reaches one fails with
  `ErrorKind::BudgetExhausted(LimitKind)`, which is not retryable, keeps the usage of
  its completed requests, and leaves the session ready for the next run; on the wire,
  `kind` stays `"budget_exhausted"` with the limit in `limit`. Requests and tokens are
  checked before each request, so the last request, or one context summary, may
  overshoot. Tokens count cached input in full, and requests without reported usage
  count as zero. Wall time starts once the session admits the run and also stops a
  pending request or tool call; a stopped tool call leaves its turn interrupted.
- **Runs can share a budget.** A `BudgetLedger` reserves a `budget::Estimate` before
  every model request, summaries and re-sends included, and commits the actual usage and
  cost after it. Once sent, a request that reports no usage, fails, or is dropped in
  flight is charged its whole estimate, since the provider may have billed it. Set one
  ledger for a harness with `HarnessBuilder::budget` (default `budget::Unlimited`) or
  for one run with `RunRequest::budget`, which replaces the harness ledger for that run.
  The built-in `SharedBudget` caps total micro-USD and tokens across every run given it.
  A request blocked only by other open reservations waits for them to settle; it is
  refused only when committed spend and its estimate pass a cap, so a refusal is final.
  The total exceeds a cap only by what requests used beyond their estimates. The
  estimate reserves `GenerationParams::max_output_tokens`, else the cataloged
  `ModelSpec::max_output` lowered to the request's sized output bound when the model's
  `Model::applies_output_bound` holds, else the model's reserved output; set one so the
  reserve covers real responses. A refused request ends the run with
  `ErrorKind::BudgetExhausted(LimitKind::Cost)` or `(LimitKind::Tokens)`, settled like a
  `RunLimits` stop, and reports `budget_ledger_cost` or `budget_ledger_tokens` in
  telemetry.
- **Budgets can carry a window quota.**
  `SharedBudget::with_quota(budget::Quota::new(period))` adds optional caps on requests,
  tokens, and micro-USD per fixed window; budgets have none by default. The first window
  opens at the first request, and the first request or commit after `period` opens the
  next. A request that would pass a quota cap is refused at once, never queued, with
  `ErrorKind::BudgetExhausted(LimitKind::WindowQuota)` (`budget_ledger_window_quota` in
  telemetry), and the same request is refused again until the window resets;
  `SharedBudget::balance().quota` reports `resets_in`. An estimate reserves the
  request's full output limit, and one that alone passes a quota cap is refused in every
  window, so set token and cost caps above one request's estimate. Tokens and cost count
  when a request settles, so requests in flight can take a window past those caps; the
  request cap is exact. Use the total caps to bound spending, and leave provider `429`
  responses to `RetryPolicy`.
- **Runs report cost in micro-USD.** A `Cost` is integer micro-USD with its
  `catalog::PricingSource`, from the `Pricing` of the model's catalog entry: built-in
  list prices, `CatalogBuilder::pricing`, or `ModelSpec::with_pricing` for a host model.
  `Usage` counts overlap: `cache_read` and a known `cache_write` are part of `input`,
  and `reasoning` is part of `output`. `reasoning` is known only while
  `reasoning_unreported_requests`, the requests whose provider reported no reasoning
  count, is zero; otherwise a zero does not mean none were used. Uncached input, cache
  reads, cache writes, and output bill at their own prices, and cache reads and writes
  fall back to the input price when no cache price is declared; built-in prices declare
  each provider's published cache-hit price, and a cache-write price where the provider
  charges one. Each request's exact cost rounds to the nearest micro-USD, halves up, and
  sums saturate at `u64::MAX`. Models without prices, such as models set with
  `HarnessBuilder::model` or `switch_model`, OpenAI-compatible servers, and plan-billed
  ChatGPT models, report no cost, with one exception: a request to such a model costs
  what its Chat Completions endpoint reports it charged, as OpenRouter does in
  `usage.cost`, with `PricingSource::Endpoint`. Only a provider specification that opts
  in reads it: `ProviderSpec::openai_compatible`, for the endpoint the user configures,
  or a host's own specification with `ProviderSpec::with_reported_cost(true)`; every
  other provider surfaces no cost. `ModelConfiguration::client_from_environment` turns
  it off for `ModelProvider::OpenAiCompatible` when `OPENAI_COMPATIBLE_REPORTED_COST` is
  `0` or `false`, for an endpoint that reports credits or another currency, and rejects
  a value other than those, `1`, and `true`. The value is taken to be US dollars, the
  harness sends no field to ask for it, and a model with prices ignores it, because a
  gateway's figure need not be the whole charge. A run's cost needs every one of its
  requests to have one. A cost prices reported tokens only: a discarded response without
  usage, such as one cut off inside its stream, is counted in
  `Usage::unreported_discarded_responses` and
  `ModelRequestActivity::unreported_responses`, never as zero tokens. What the request's
  other responses reported stays counted and priced, and the cost is a lower bound while
  that count is not zero. A request that ended with such responses and no other adds no
  tokens and no unreported request, and a `BudgetLedger` is charged its whole estimate.
- **Runs stream typed events.** `run.into_parts()` returns an `EventStream` (a
  `futures::Stream` of `RunEvent`) and a `RunHandle`. `EventStream::run_id` returns the
  run ID before the run starts. Each event has the run ID, a gap-free `seq`, and a
  timestamp in Unix milliseconds. Events report the admitted turn with its session, turn
  index, and catalog model ID, assistant text, reasoning, tool calls with their
  arguments (`ToolCallRequested`, before each call runs) and results with structured
  outcomes such as a command's exit code, per-request usage and cost, context
  reductions, each retry a built-in client sends (`Retrying`, with its attempt, delay,
  and `ErrorKind`, before the wait), and a successful run's committed `Output` item. A
  built-in client on any protocol (Responses, Chat Completions, or Anthropic Messages)
  streams each turn response as `ItemDelta` events (`Delta::Text`, `Delta::Reasoning`,
  or `Delta::ToolArguments`). Each goes to the response's reasoning, message, or
  tool-call item, which starts at its first fragment and completes after the response. A
  streamed final answer's text completes a `Message` item before the validated `Output`.
  A discarded response, such as an invalid answer that is re-requested, completes its
  reasoning and message items with the text it streamed; its tool-call items stay open.
  `Completed` is always the last event, also after a failure or cancellation; items
  still open then were interrupted. It follows settlement, so the transcript then holds
  the terminal status of a run that emitted `Started`, unless persistence cleanup
  failed. Delivery is lossless: the run waits while the stream is full, so read it while
  awaiting the outcome. Cancelling still resolves a run whose stream is full. Dropping
  the stream discards events without stalling the run. Events carry session content, so
  never export them as telemetry. Every type derives `serde` and `schemars::JsonSchema`;
  the schema is committed in `crates/ag-harness/schema/run_event.json`.
- **Turns have no tool-call limit.** Cancellation and the `ContextBudget` bound a turn.
  Within a turn, requests only append, so they share one cached prefix, until tool
  traffic grows a request past the budget, or until clearing the older results that
  later calls superseded would save a quarter of a request; that request replaces all of
  them with notices naming the newer call. An over-budget request is sent as a reduced
  copy without an extra model call, reduced deeply once so several later requests append
  to it unchanged. First, older tool results that a later call superseded (a re-read of
  the same target, an applied write to the file read or written earlier, or a rerun of
  the same command) become notices naming that call, or the latest such write. Then the
  new round's results above 25% of the input budget are cut (a `read` result by whole
  lines or items, any other to a head and tail excerpt), and its largest results are cut
  to one common size while together they exceed 50%. Then, down to 50% of the budget and
  oldest first, the other older tool results become notices (`read` notices name the
  target and say its content is not available until read again; `bash`/`write` notices
  keep the outcome and say not to repeat), then older reasoning and `write` patches are
  cleared (the text a model wrote beside its calls, `ToolCall::assistant_text`, is
  kept); the rounds holding the newest five results are reduced only after everything
  older, and the newest rounds' reasoning, within 10% of the input budget, is kept after
  their results are cleared, so a model's notes in reasoning outlive the results they
  describe (it is cleared before a replayed turn would be dropped, and those rounds are
  dropped below only when the request would not fit otherwise). If that is not enough,
  the oldest replayed turns and then the current turn's oldest tool rounds are dropped
  whole, down to 70%, behind an appended note listing the files they modified and read,
  the commands they ran, and their other reads, whose results are not available until
  read again. Only as a last resort are the latest tool round's results cut further and
  its `write` patches replaced by their recorded outcome. Every reduced message keeps
  that form in later requests. Stored messages are never changed;
  `ModelRequestActivity::context` reports each reduction. A request that still cannot
  fit fails with `TurnError::ContextBudgetExceeded`.
- **Earlier rounds can be summarized instead.** `Harness::context_summaries` with
  `ContextSummaryPolicy::Enabled` lets a request that still exceeds 50% of the budget
  after superseded results are cleared and oversized results capped first ask the model,
  in one extra request, to summarize the current turn's earlier tool rounds. The latest
  round and the rounds before it within a quarter of the budget stay whole; the rest are
  sent as one note carrying the summary and listing their files, commands, and reads, in
  this and later requests only. A summary is requested only when the rounds not yet
  offered to one weigh a fifth of the budget, and is accepted when it matches the
  summary schema, fits 15% of the budget, and is smaller than its source. When
  `Model::keeps_prefix_across_schemas` holds (DeepSeek, Kimi, Qwen, Z.ai, Tencent, and
  Gemini through `ModelClient`), the request is the turn's last request with the summary
  instruction appended and `ModelRequest::prefix_schema` set, so the provider serves it
  from the cached prefix; otherwise, or when that does not fit, it is a tool-free
  request of its own at low reasoning effort. A cataloged summary model (see
  [Model catalog](#model-catalog)) always gets a request of its own. Invalid output is
  corrected like a final output; a failed summary falls back to the steps above, and the
  turn stops asking after two failures. Summary requests count toward the turn's model
  requests (`ModelRequestPurpose::ContextSummary`);
  `ContextActivity::summarized_tool_calls`, `TurnReport::context_summary_failures`, and
  `ContextSummary*` lifecycle events report them. Summaries are disabled by default.
- **Requests are weighed with the model's estimator.** `HeuristicContextEstimator`
  weighs message payload and tool definitions at per-model rates of tokens per 1,000
  bytes, plus fixed tokens per message, per tool definition, and per request, and can
  count an output schema the provider renders into the prompt. `DEFAULT` is four bytes
  per token with four tokens per item; a `ModelProfile` declares measured parameters
  with `with_estimator`, and harnesses built from its registration use them.
- **Provider usage calibrates the estimate.** Each response's reported input tokens
  calibrate later requests: a line through the first reported request, sloped by the
  steepest token growth since and lifted over every report, so providers' fixed
  per-request cost does not inflate large requests. A first request below a tenth of the
  input budget only offsets the estimate by its excess tokens until a larger request
  measures the slope. Projection, admission, and fitting keep calibrated requests within
  95% of the input budget, and use 90% until usage measured the slope. The calibration
  lives in memory, is shared by a harness and its sessions, and resets when a session
  switches model or the estimator is replaced. `ModelRequestActivity::estimated_weight`
  and `calibrated_weight` report what each request was fitted as.
- **A provider context-window rejection is recovered in the turn.** A request the
  provider rejects with `ModelErrorType::ContextOverflow` caps later requests at 75% of
  its estimated weight, and the turn refits and re-sends it, up to twice per turn. A
  refit that cannot shrink below the cap, or a third rejection, fails the turn with the
  provider's error. The cap is part of the calibration, so later turns stay below it
  until the model or estimator changes. `TurnReport::context_overflow_recoveries` counts
  the re-sends, and `LifecycleEventKind::ContextOverflowRetried` reports each one.
- **The estimate margin follows measured error.**
  `ModelProfile::with_estimate_margin(max_output, under_count_percent)` reserves the
  maximum output plus the margin that keeps a request filling 95% of the input budget
  within the window while its real tokens run `under_count_percent` over the estimate.
  Declare the estimator's largest measured under-count plus a buffer; denser content is
  left to calibration and overflow recovery.
- **Requests carry a prompt-cache key.** Every turn request of a durable session carries
  one key derived from a hash of the session ID, stable across handles and resume; each
  stateless turn gets a fresh key shared by its tool loop. `ModelRequest::cache_key`
  exposes it to `Model` adapters. Built-in providers send it as `prompt_cache_key` to
  Muse, Kimi, Tencent TokenHub, and `OpenAI`, which reuse a cached prefix for requests
  sharing a key, and leave it off for Qwen, DeepSeek, Z.ai, MiniMax, and Gemini, which
  cache prefixes without one. The `ChatGPT` plan also receives it as the `session-id`
  header, which that backend routes by. Checkpoint and round-summary requests carry
  none.
- **Read results are bounded as they run.** One `read` result may weigh 25% of the
  calibrated input budget: a `file` or `show` read keeps its leading whole lines and
  states the lines shown, the file's line count, and the exact `offset` and `limit` that
  fetch the next page (a first line too long to show whole shows its first bytes). A
  `list` or `search` keeps whole items, a `diff` whole lines (or the first bytes of the
  first one when none fits). One response's results may weigh 50% together: the first
  that fit are kept, and every later `read` is answered with a `deferred` result
  repeating its exact arguments, reported as `ToolActivity::ReadDeferred`, for the model
  to fetch in a later response.
- **Identical reads are answered from the earlier result.** A `read` whose arguments
  match an earlier read of the same turn returns a short note naming that call instead
  of running again, while the last request still carried the earlier result whole, no
  `write` or `bash` call ran since, and the result is larger than the note. The turn
  report lists it as `ToolActivity::ReadRepeated`. `write` and `bash` always run, and so
  does a rejected `read`: repeating it returns its feedback again, which for arguments
  the action rejects repeats them beside the closest call the action accepts.
- **Invalid final output gets two corrections.** A final answer that is not valid JSON,
  violates the schema, or was stopped for repeating itself
  (`ModelError::RepetitiveOutput`) is re-requested with short, request-only feedback up
  to twice per turn; `TurnReport::output_corrections` counts these retries, each
  rejected request is reported with `ModelRequestActivity::rejected_output`, and a third
  rejection fails the turn, unless the model offers a fallback structured-output mode
  (`Model::structured_output_fallback`). The turn then switches its requests to that
  mode for one last attempt, and at once when a natively constrained answer repeated
  itself; it switches at most once. `TurnReport::structured_output_fallbacks` lists the
  switch, `ModelRequestActivity::structured_output` names each request's mode, and
  `LifecycleEventKind::StructuredOutputFellBack` reports it to observers and traces.
- **An empty response is asked again once.** A response that finishes with neither an
  answer nor a tool call (`ModelError::InvalidResponse`) keeps the turn's history and is
  followed by request-only feedback asking for the next tool call or the final answer.
  The retry counts in `TurnReport::output_corrections`, apart from the two corrections
  above, and the empty request is reported with `ModelRequestActivity::rejected_output`
  and its usage. A second empty response in a row fails the turn with that error; any
  accepted response in between allows another retry.
- **Tool arguments are repaired where the schema leaves one reading.** Before a tool
  runs, a string holding JSON of the declared type (an object, array, number, or
  boolean) is decoded, and an optional property sent as a `null` or empty string its
  schema excludes is left out. Anything else, including a property the schema does not
  declare, reaches the tool as sent. The session records and replays the arguments the
  model wrote, not the repaired ones. `TurnReport::repaired_tool_calls` lists each
  repaired call with its position in `TurnReport::tool_calls` and the kinds of repair
  made (`ArgumentRepair`), and a live `ToolCallItem` carries the same kinds as
  `argument_repairs`; a repaired call its tool still rejects is reported as both.
- **Malformed tool calls get error results.** A call whose arguments its tool cannot
  decode, such as invalid JSON or a misspelled field, is journaled with its raw
  arguments and answered with an error result naming the problem, the arguments
  received, and the tool's fields, while the other calls of the same response still run.
  `TurnReport::malformed_tool_calls` counts them and each is listed as
  `ToolActivity::MalformedArguments`. A third consecutive response made only of
  malformed calls to enabled tools fails the turn; any other call resets the count.
- **Unavailable tools get error results.** A call to a tool the turn does not enable, or
  to a tool that does not exist, does not run and does not fail the turn: it is
  journaled and answered with a `"status": "unavailable"` error result listing the
  available tools, emits `LifecycleEventKind::ToolDenied` with a
  `ToolUnavailableReason`, and is listed as `ToolActivity::Unavailable`. A name
  providers could not replay, such as `container.exec`, is kept with each other
  character replaced by `_`; only an empty name fails the response. Tool metrics record
  these calls with `error.type` `tool_unavailable`.
- **Reused call identifiers are numbered.** Some providers number the calls of each
  response from zero, such as `read:0`, so a later response repeats an identifier. A
  call whose identifier its session already holds, in any stored turn, is recorded and
  run as that identifier followed by `-` and the next free number, such as `read:0-2`;
  its result, events, and journal records carry the same identifier. Every other
  identifier is kept as the provider sent it.
- **Repeated tool calls are nudged, then stopped.** A call that matches an earlier one
  in tool, arguments, and result is counted within the turn's last 12 calls, including
  reads answered from the earlier result; every call to an unavailable tool counts as
  identical, whatever its name and arguments. A `write` or `bash` call that ran unlike
  any in that window restarts the count. At three identical calls the next request
  carries request-only feedback asking the model to stop, counted by
  `TurnReport::repetition_nudges`; at five the turn fails with
  `TurnError::RepeatedToolCalls`. Both emit `LifecycleEventKind::ToolCallsRepeated`.
- **Results fetched again after their removal are bounded.** When a task needs more than
  the context window holds, context fitting removes earlier results and the model may
  fetch them again, only for them to be removed again; every such request succeeds, and
  the calls are too far apart to count as repeated. The turn therefore also counts each
  call that returns the same result as an earlier identical call whose result was
  removed or cut to fit the window; a result cleared because a newer call superseded it
  does not count. Each distinct result the turn acquires earns one credit, up to 12, and
  each refetch spends one; the turn acts only while the credit is spent and one result
  reached its threshold. An investigation that reaches a new result for every refetch
  may therefore revisit a file any number of times, while a loop that starts after long
  progress is corrected within 12 further refetches. From the third fetch of one result
  the next request carries request-only feedback telling the model to work from what it
  still has and to read narrower ranges; from the fifth, in a later response, the turn
  fails with `TurnError::RemovedResultsRefetched`, which reports
  `ErrorKind::Repetition`, is labeled `removed_results_refetched` in telemetry, and says
  the task does not fit the model's context window. The feedback is sent once, and again
  only after the credit refilled to 12. An applied `write` restarts every count, so a
  turn that keeps editing is never stopped, however long it runs. A model that acquires
  one new result per refetch, even a cheap one such as a varied search, is not stopped.
  The feedback and the stop are counted and emitted like those of repeated calls.

Input is anything `Into<TurnInput>`: a string, or ordered `InputBlock`s mixing text with
PNG/JPEG images for models that declare image support.

## Tools and permissions

| Tool    | Add with              | Does                               | Also requires                                 |
| ------- | --------------------- | ---------------------------------- | --------------------------------------------- |
| `read`  | `ToolSet::with_read`  | Read, list, search, and show files | A `Repository`                                |
| `write` | `ToolSet::with_write` | Apply one bounded unified diff     | A `Repository`                                |
| `bash`  | `ToolSet::with_bash`  | Run a command in a sandbox         | `TurnOptions::with_bash(BashConfig)` per turn |

`Repository::new` requires a trusted Git executable outside the worktree. Comparisons
(`diff`, `show` of the base side) additionally need a host-pinned `ComparisonBase` in
`TurnOptions::with_comparison_base`.

Tool arguments tolerate common model quirks without widening the advertised schema:
`read` `offset` and `limit` also accept a canonical decimal string such as `"500"`, and
the action `read` means `file`. A `read` path may also be absolute: one inside the
repository root, as configured or canonicalized, is read as its repository-relative
remainder, and the journaled call, its events, and its replay carry that relative path.
`/` alone means the root, and any other absolute path returns a corrective error. A
`search` matches case-sensitively unless `ignore_case` is set, and one that matches
nothing returns a `hint` to search for identifiers or exact error strings. `write`
recounts hunk line counts from the hunk body, like `git apply --recount`. A hunk applies
at its header line when it matches there exactly or ignoring trailing whitespace;
otherwise it applies only at its single exact match in the file as already changed by
earlier hunks, or failing that its single match ignoring trailing whitespace. The
result's `adjusted_hunks` reports each relocated or whitespace-tolerant hunk, and its
`current` shows the written file's lines around each change, with three lines of
context, as `start_line`/`end_line`/`content` windows numbered like a `read` result,
beside the file's `total_lines`. A new file shows its head, and a removal the lines
around it. The windows hold at most 60 lines and 8 KiB of file text together; past that,
`omitted` lists each line range left out and the `offset` to read the first from.
Ambiguous or unmatched hunks reject the whole patch, and insertion-only hunks still need
an exact `-N,0` anchor. A `read` `list` or `search` path that matches no repository file
returns a corrective tool error rather than an empty result.

A call is journaled and replayed with the arguments the model sent: the same keys, in
the same order, with the same values, as compact JSON (`ToolCall::arguments_json`). Only
a resolved absolute `read` path and a `write` patch cleared to fit the context take the
place of what was sent, where it was sent; a key the tool ignores, such as a `bash`
`timeout`, is kept only with a short scalar value; and arguments sent as an array of the
fields replay as the decoded object. A model imitates the calls in its history, so
replaying them reordered or without keys it sent explicitly would teach it a form it
never wrote. Repeat detection compares a built-in tool's calls by their decoded
arguments, whatever the key order or repaired form, and a host tool's calls by their
arguments text as the model sent it. Malformed calls are not compared; the limit on
consecutive responses made only of malformed calls bounds them.

### Delegation (experimental)

`RunRequest::delegation(Delegation::new())`, or `TurnOptions::with_delegation`, offers
one more tool for that run only: `delegate`, advertised after the tools of the run's
`ToolSet`. It is off by default, no `ToolSet` holds it, and it is never stored with the
session, like `RunLimits`. A host tool already named `delegate` keeps the name, and the
run then does not delegate.

The model calls `delegate` with a `question`. The harness answers the call with a child
loop in the same process:

- **What the child gets.** The run's model, or the one the harness names for children
  (see below), a short task prompt of its own, and the question; none of the run's
  history, system prompt, instructions, or repository instruction files. It is offered
  only the built-in `read`, on the run's `Repository` and `ComparisonBase`, so the
  harness needs a repository, and the model must accept the answer's schema. It cannot
  write, run commands, ask for approval, or delegate again, and nothing of it is stored
  in the session.
- **The child's model.** `HarnessBuilder::delegate_model_selector` names the catalog
  model that answers children, such as a smaller one; `Harness::set_delegate_model` and
  `Session::set_delegate_model` name a catalog entry later, and `delegate_model` returns
  the choice. Without one, children run on the run's model with its reasoning effort and
  generation parameters; the harness never picks another model by itself. The named
  model must be answered by the session model's server, so a child never sends what it
  reads where the session does not: both models report the same provider name in their
  metadata, and a session model selected from the catalog has the same built-in
  provider. For every provider, both models must also return the same `Model::endpoint`,
  so the rule is the same provider and endpoint: one provider can be configured on
  several base URLs, such as a gateway beside the direct API (built-in clients return
  their base URL; trailing slashes are ignored). Unknown metadata is refused, and so is
  an unknown endpoint of a host-implemented or OpenAI-compatible model. This is stricter
  than the default summary model's test, which compares providers only. The named model
  must also declare `tool_calls` and accept the answer's schema. Native structured
  output is not required: the child answers in its model's own structured-output mode.
  Anything else fails the build or the call with
  `HarnessBuildError::DelegateModelUnsupported`, never a turn. A selector that resolves
  to the session's own model names nothing. A child on a named model sends requests with
  that model's identifier, priced at its prices, sized by its own profile and estimator
  like a summary model, metered by its own `max_concurrency`, and bounded by its
  cataloged output limit; it takes neither `model_reasoning_effort` nor the run's
  generation parameters, and its requests carry no session cache key. The named model
  calibrates estimates of its own, shared by its children and never with the run's
  model. The choice is not stored: a resumed session uses that of the harness that
  resumes it. `switch_model` checks it against the new model, keeps it while the new
  model's server answers it, also for a model registered without a catalog entry, and
  drops it otherwise, so children run on the new model and `Session::delegate_model`
  returns `None`; the switch does not fail for it. The session's next turn reports the
  drop once, as `TurnReport::delegate_model_warning` and, in a streamed run,
  `RunEventKind::DelegateModelDropped`: a `DelegateModelWarning` with the dropped
  `model` and a `message`. Naming a model again before that turn cancels the warning.
- **What comes back.** The child answers in a fixed schema, through the turn's ordinary
  structured output: a `summary`, a `found` flag, and up to 12 `locations`, each a
  `path`, a one-based `line`, and a `quote` of at most 240 characters from that line.
  The call's result is JSON:
  `{"status": "verified" | "unverified" | "not_found", "summary", "locations": [{"path", "line", "quote"}]}`.
  The status is `verified` only when the answer cites at least one location and every
  location matched; `not_found` when the child says it found nothing and cites nothing,
  with a `hint` that nothing in the worktree was confirmed; and `unverified` otherwise.
  The child's `read` results never enter the run's context, so
  `Delegation::with_max_answer_bytes` (8 KiB by default) is the only bound on what one
  call adds to it. A result over the cap drops locations from the end, counted in
  `omitted_locations`, and then cuts the summary; it stays valid JSON, so a cap below
  its fixed fields, a few hundred bytes, is exceeded by them.
- **Verification.** Before the model sees the answer, the harness reads every cited line
  as `read` would: a repository-relative path, or an absolute one inside the repository,
  opened without following symbolic links and decoded as UTF-8 without its line ending.
  The quote and the line are trimmed of surrounding whitespace and then compared byte
  for byte, so tabs, inner spaces, and letter case must match. The quote verifies when
  it has at least 8 non-whitespace bytes and is the whole line or a contiguous part of
  it; a shorter quote, such as a lone brace, or one that spans lines never does. A
  `read` of a file numbers only the first line it returns, so a child may miscount: when
  the cited line does not hold the quote, the harness reads the five lines on either
  side of it once, and a quote found there verifies, with the result naming the nearest
  line that holds it in place of the cited one. A path outside the repository, a missing
  file, a directory, a symbolic link, lines past the end, a line longer than `read`
  returns, and a line that is not UTF-8 are mismatches, never errors. These reads, at
  most two per location, are not tool calls: they count toward no limit, emit no events,
  and stop when the run is cancelled.
- **Correction.** A child whose answer is `unverified` gets one correction: a second
  loop that continues its conversation with the locations that did not match and why
  each failed (no such file, a line past the end, text not at or near that line, a quote
  too short), never with what a file holds, within what
  `Delegation::with_max_model_requests` and the run's limits still leave. The corrected
  answer replaces the first, unless it only withdraws what the first cited by saying
  nothing was found; then, as when the correction gives no answer or no request is left
  for it, the first answer stands. An answer that still fails has `status` `unverified`,
  a `hint` to check the cited places before relying on them, and `"verified": false` on
  each location that did not match, so the others need no recheck. Output that violates
  the schema is re-requested by the loop itself and uses none of this correction.
- **Limits.** `Delegation::with_max_model_requests` caps one child (20 by default). The
  child's requests draw on the run's `BudgetLedger`, at the prices of the model that
  answers them, and its requests, tokens, and tool calls count toward the run's
  `RunLimits`. A child's request to a named model without prices has no cost unless its
  endpoint reports one, and a turn's total needs a cost for every request. A named model
  without prices is therefore refused when the session's model has prices, unless its
  `Model::reports_cost` is `true` (a built-in client whose provider specification reads
  the reported cost), since its requests would otherwise spend nothing against a cost
  cap. A child never takes the run's last model request or tool call: one of each is
  kept back so the run can use the answer, and a call that would leave the child nothing
  is refused in its result. A child has no time limit of its own; cancelling the run, or
  the run's wall-clock limit, drops it, and a request dropped in flight is charged like
  any other.
- **Failures.** A child that stops at a limit, fails, or answers nothing ends only its
  call: the result is a JSON error with `status` `limit_reached`, `failed`, `no_answer`,
  or `invalid_arguments`, and the run continues. Its `hint` says what the run can still
  do; when the run's own limit stopped the child, it tells the model to answer with what
  it has.
- **Reporting.** The child's requests are listed in `TurnReport::model_requests` as
  `ModelRequestPurpose::Delegated` with `delegate_call_id`, as each completes, so the
  run's usage and cost include them, also when the run is cancelled. The call itself is
  a `ToolActivity::Delegate` with a `DelegateOutcome`, whether its answer was `verified`
  or `not_found` (neither for an unverified one), and the `corrections` it took; the
  call's streamed item carries the last three as `ToolCallOutcome::Delegate` when the
  child answered. A streamed run tags the child's `RunEventKind::ModelRequestCompleted`
  events with `delegate_call_id` and emits a `RunEventKind::DelegateToolCall` for each
  of the child's tool calls, which open no items. Lifecycle `ModelRequestStarted` and
  `ToolRequested` events of the child carry the same `delegate_call_id`; their later
  events share their identifiers. `LifecycleTraceObserver` nests the child's `chat` and
  `execute_tool` spans under the `execute_tool delegate` span and tags them
  `agentty.delegate.call_id`.

### Instruction files

`instruction_files` hands the model the repository's `AGENTS.md` files, falling back to
`CLAUDE.md` in a folder without one:

```rust
use ag_harness::{Harness, InstructionFiles};

fn instructed(harness: Harness) -> Harness {
    let files = InstructionFiles::default().with_global("/home/me/.app/AGENTS.md");

    harness.instruction_files(files)
}
```

A new session's system prompt gains the global file and the repository root's file,
together cut to 32 KiB, and keeps them on resume. A folder's own file arrives under
`instruction_files` in the first successful file `read` or `write` result for that
folder or below; it arrives again once context reduction has cleared that result.
Without this setting the harness reads no instruction files.

### Bash

`BashConfig::native` and `BashConfig::new` select the native sandbox: Bubblewrap,
Landlock, and seccomp on Linux; Seatbelt on macOS. Both need a helper executable, set up
as [Embedding](#embedding) describes, and a trusted Bash. `BashConfig::for_executor`
selects your own `BashExecutor` instead, such as
`UnsandboxedExecutor::without_isolation` for hosts already inside a container or VM.
Each executor reports its `Enforcement` (none, filesystem, or filesystem and network),
and the `bash` tool description tells the model exactly that.

`HarnessBuilder::sandbox`, or `Harness::sandbox` on a harness built another way such as
`Harness::from_registry`, decides what a native configuration does where the sandbox
cannot run: no helper, no `bwrap` (default `/usr/bin/bwrap`), unprivileged user
namespaces disabled, no usable `/usr/bin/sandbox-exec`, or another platform. Before a
turn offering `bash` is admitted, the harness checks the sandbox until one check
succeeds for the configuration, so a remedy applied while the host runs takes effect at
the next turn:

| `Sandbox`                                          | Where the sandbox cannot run                                               |
| -------------------------------------------------- | -------------------------------------------------------------------------- |
| `Native { if_unavailable: Unsandboxed }` (default) | Commands run without isolation, and every such turn reports a warning      |
| `Native { if_unavailable: Refuse }`                | Each turn offering `bash` fails with `ErrorKind::SandboxUnavailable` first |
| `Unsandboxed`                                      | Commands always run without isolation, without a warning                   |

The warning is a `SandboxWarning` naming the `SandboxUnavailableReason`, a message, and
a remedy. A streamed run emits it as `RunEventKind::SandboxUnavailable`, and every
turn's `TurnReport::sandbox_warning` carries it, including `run_once`, `Harness::turn`,
and `Session::send`. Its message and remedy are written for the person using your
application, such as "Install bubblewrap", so you can show them as they are;
`SandboxUnavailableReason::remedy` documents what your own configuration can change
instead.

`sandbox::run_command` runs one command with a `BashConfig` and `Sandbox` outside any
turn, the way a turn's `bash` call would, and returns its `CommandOutcome` with the
warning a turn would report. Use it for commands your application runs on its own behalf
over content that commands could have written, such as the repository's Git hooks, so
they run in the same sandbox. Nothing is journaled.

The workspace is read-only unless you grant `with_write`. Everything else is explicit
too:

| Grant                       | Native sandbox effect                                                                                                                                                          |
| --------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `with_system_reads`         | Reads the system directories Bash, Git, and toolchains need (`/usr`, `/System`, the Command Line Tools on macOS; `/usr`, `/lib*`, `/etc`, private `/proc` and `/dev` on Linux) |
| `with_read`                 | Reads one more directory, such as `~/.rustup` or `/opt/homebrew`                                                                                                               |
| `with_write`                | Writes beneath a workspace directory; `with_write(".")` grants the whole worktree                                                                                              |
| `with_temporary_directory`  | Reads and writes one directory outside the workspace, exported as `TMPDIR`; give each session its own                                                                          |
| `with_network`              | Allows IP connections, listeners, and name resolution; denied by default                                                                                                       |
| `with_full_disk_read`       | Reads everything except hidden paths, as Claude Code and Codex do; always hides the keychain and other credential stores                                                       |
| `with_hidden_path`          | Hides one path, such as a project's `.env`, from reads and writes; refused inside a writable directory                                                                         |
| `with_writable_root`        | Reads and writes one directory outside the workspace, every home directory, and system directories                                                                             |
| `with_host_cache_directory` | Reads and writes one of the host's own dependency cache directories, such as `~/.cargo/registry`; the user must accept the risk                                                |
| `with_host_cache_file`      | Reads and writes the contents of one host cache file, such as Cargo's `.package-cache` lock                                                                                    |
| `with_unix_socket`          | Allows connecting to one Unix-domain socket, such as `ssh-agent`'s, pinned when configured; on macOS, and on Linux 7.1 or later without `with_network`; otherwise Linux warns  |
| `with_excluded_command`     | Runs explicitly approved plain commands of one pinned program outside the sandbox, without a shell                                                                             |
| `with_unsandboxed_requests` | Lets the model ask, with an `outside_sandbox_reason`, to run any command outside the sandbox once explicitly approved                                                          |
| `with_excluded_environment` | Passes one environment value to excluded and requested commands only                                                                                                           |
| `with_environment`          | Passes one environment value, up to 64                                                                                                                                         |
| `with_reserved_environment` | Passes one of up to eight host-reserved values, such as build job limits, that never take the place of a `with_environment` value                                              |
| `with_sandbox_environment`  | Passes one `with_environment` value only to commands that run under isolation, such as a marker that they are sandboxed                                                        |
| `with_host_information`     | Exposes host details such as `uname`; required                                                                                                                                 |

Grants are paths: the sandbox never walks a granted directory, so a toolchain-sized read
grant or a large `target/` or `node_modules` costs nothing per command. Links resolve to
their targets, which stay subject to the policy, so a link inside the workspace works
while one leading elsewhere cannot be followed. Hard links already inside a write grant
are files of that grant; commands cannot create new ones that reach outside it.

Git metadata is read-only, as in Codex: the `.git` entry at the top of each write grant
and the Git directories the workspace's `.git` resolves to, including a linked
worktree's administration and common directories. Commands can run `git status`,
`git diff`, and `git log`, but staging, committing, stashing, and creating or switching
branches fail with a permission error, as do hook runners that stash the work tree
unless given explicit files. The `bash` description tells the model so, and points
scratch files at `TMPDIR` when the configuration grants a temporary directory. Your
application commits what commands change, after the turn. Every command starts with
`GIT_NO_LAZY_FETCH=1`, so Git does not fetch a missing object of a partial clone,
whatever `with_environment` grants. macOS also keeps a missing `.git` from being created
at the top of a write grant, in any letter case. A repository nested deeper, such as one
`git init` creates in the temporary directory, is the command's own and stays writable,
so host tools must not trust the configuration of a repository nested in the workspace.
A command the sandbox refuses to start, for example because a granted directory is
missing, comes back to the model as a rejected tool call, and the turn continues.

Coding sessions follow the sandboxes of Claude Code and Codex:

- `with_full_disk_read` always hides the keychains, browser profiles, and common
  credential stores (`~/.ssh`, `~/.aws`, `~/.config/gh`, `~/.git-credentials`,
  `~/.npmrc`, Cargo's credentials, agent tokens, and more; the `with_full_disk_read`
  docs list them) under the account's home directory and any different `HOME`, where
  variables such as `XDG_CONFIG_HOME`, `CARGO_HOME`, `GNUPGHOME`, or `KUBECONFIG` move
  them, plus `/run/secrets`, and the network grant never reaches the keychain service.
  It also hides every other entry beside the session's temporary directory, so give each
  session its own directory inside a dedicated parent; a parent that contains the
  workspace or a home directory is refused, as is full-disk read when the account has no
  home directory. Pass tools a credential such as `GH_TOKEN` with `with_environment`;
  never grant the keychain.
- A writable root lets commands plant code that host tools run later, so it is refused
  inside any home directory, even for caches: Cargo, Go, and Git use cached entries
  without re-verifying them. Point tool caches at the session's temporary directory
  through the environment instead (`CARGO_HOME`, `npm_config_cache`, `GOMODCACHE`,
  `GOCACHE`, `PIP_CACHE_DIR`, and similar).
- `with_host_cache_directory` is the one narrow exception, for a user who explicitly
  accepts that sessions can tamper with packages every later build on the machine uses.
  It pins the directory when granted, refuses a link, and refuses commands once the path
  resolves elsewhere; commands cannot remove or replace the directory itself. It is
  refused for a home directory or its ancestors, anything overlapping a hidden path or
  credential store (so `~/.cargo` is refused while `~/.cargo/registry` is allowed), a
  directory on `PATH` such as `~/.cargo/bin`, the workspace and its Git metadata, other
  write grants, and system directories. `with_host_cache_file` grants a lock file's
  contents only, never removing or replacing it.
- An excluded program runs unsandboxed only when the `ApprovalHandler` decides
  `Decision::AllowUnsandboxed` on a call marked `ToolEffects::ExecutesUnsandboxed`;
  `Allow` keeps it sandboxed. The harness runs the pinned executable directly with the
  exact argument vector `ApprovalRequest::command` shows, with no shell, and only for
  plain printable-ASCII words without quotes, globs, `~`, `$`, or operators. It gets a
  minimal environment the host controls: a sanitized `PATH`, `HOME`, `USER`, `LOGNAME`,
  `LANG`, `LC_*`, and `TERM` from the harness, and `with_excluded_environment` values,
  never the sandbox's values or temporary directory. Excluding a program trusts it
  fully: it runs whatever its arguments name and follows configuration in the workspace,
  such as a `compose.yaml` or `.cargo/config.toml`, which the approval does not show.
  The model-facing `bash` description names excluded programs.
- `with_unsandboxed_requests` lets the model ask to run any `bash` command outside the
  sandbox, as Claude Code's `dangerouslyDisableSandbox` does, by adding an
  `outside_sandbox_reason` (nonblank, at most 1000 characters) that the `bash` schema
  then offers. The call is marked `ToolEffects::ExecutesUnsandboxed`,
  `ApprovalRequest::reason` carries the reason, and `ApprovalRequest::command` shows
  `[<bash>, "--noprofile", "--norc", "-c", <command>]`. Only
  `Decision::AllowUnsandboxed` runs it outside, through the shell, with the same minimal
  environment as excluded programs and no temporary directory; the Bash executable must
  lie outside every writable place. Each approval trusts arbitrary shell source with the
  user's full access, and the reason is the model's untrusted claim: show the exact
  command and escape the reason. It applies only to executors that enforce isolation.
- A sandboxed command that fails with an operating-system denial in its output, such as
  `Operation not permitted`, gets a hedged `sandbox` note in its result, and its
  `ToolCallItem` sets `likely_sandbox_denial`. A failed stage of the final pipeline
  counts as a failure even when the command exits zero, as in `command 2>&1 | tail`; the
  result's exit code is unchanged. The guess is advisory and the command's own output
  can trigger it: never rerun a command outside the sandbox automatically. Under
  `with_unsandboxed_requests` the note also tells the model it may ask to rerun the
  command with an `outside_sandbox_reason`.
- Host executors receive hidden paths only by declaring
  `BashExecutor::supports_hidden_paths`.

Upgrading `ag-harness` can change what the native sandbox enforces, as this release does
for the macOS network grant (TLS trust evaluation added, the keychain service removed):
change your policy revision when you upgrade. Enforcing a grant or a denial is the
selected executor's job. Long output keeps each stream's start and end within the
capture budget (`capture_bytes`, up to `BashConfig::MAX_CAPTURE_BYTES`; hosts usually
pass `BashConfig::DEFAULT_CAPTURE_BYTES`). The budget caps captured bytes only: `bash`
results are not deferred by the per-round result share, so a larger budget spends more
of the context window per command. The omitted byte counts are on the `CommandOutcome`.
Command intents are recorded before spawning; await `settled()` (and
`retry_settlement()` after failures) so unresolved commands never block new turns
silently.

## Models

For any built-in provider selected at runtime, use `provider::ModelConfiguration`, which
reads the provider's key and endpoint through an injected environment lookup:

```rust
use ag_harness::model::ModelClient;
use ag_harness::provider::{KIMI_K3, ModelConfiguration, ModelProvider};

fn kimi() -> Result<ModelClient, Box<dyn std::error::Error>> {
    Ok(ModelConfiguration::new(ModelProvider::Kimi, KIMI_K3)
        .client_from_environment(|name| std::env::var(name))?)
}
```

A host that reads the model from a setting parses its `provider/model` text with
`provider::ModelChoice` and checks the setting's base URL with
`provider::checked_base_url`; their rustdoc states what each accepts and refuses. Every
client and `LocalServer` applies the same check: with a key or a sign-in, a base URL is
`https`, or plain `http` to a loopback address. `client_from_environment` and
`local_server` fail with `ModelConfigurationError::InvalidBaseUrl`, which names the
provider's variable, and `ChatGptSignIn::start` with `ChatGptSignInError::AuthUrl` for
`CHATGPT_AUTH_URL`.

For diagnosis, `ModelClient::with_exchange_recording(directory)` writes each provider
request and response to numbered files in a per-process directory inside `directory`,
and `client_from_environment` turns it on for the absolute path
`AG_HARNESS_EXCHANGE_DIR` (`EXCHANGE_DIRECTORY_ENV`) names. Request header values other
than a few protocol constants and the endpoint's credentials, base path, and query are
withheld, but bodies are written as they are: the files hold the prompts, the repository
content they carry, and the model's output. The files are created for the user alone,
and an existing directory other users can access, or a path with a `..` component, is
refused. The files are written by a thread of their own, so call
`model::flush_exchange_recordings(timeout)` before the process exits to keep the last
exchange. The harness does not hide the directory from the commands a model runs: name
one outside every path they can write, and keep the variable out of their environment. A
recording that ends is reported once on standard error, or to the function
`with_reported_exchange_recording` takes. The `ag-router` guide lists the files and
rules.

`ModelProvider::OpenAiCompatible` serves any model of a local or self-hosted
OpenAI-compatible server (Ollama, llama.cpp, LM Studio, vLLM). Its API key
(`OPENAI_COMPATIBLE_API_KEY`) is optional and its base URL
(`OPENAI_COMPATIBLE_BASE_URL`) defaults to Ollama's `http://127.0.0.1:11434/v1`. The
harness cannot know such a model, so `ModelProvider::declared_profile` returns the
profile the environment declares (`OPENAI_COMPATIBLE_CONTEXT_WINDOW`, default 32,768;
`OPENAI_COMPATIBLE_MAX_OUTPUT_TOKENS`, default a quarter of the window, at most 8,192)
under the default estimator with a 50% margin. `ModelProvider::local_server` returns a
`LocalServer` for that endpoint, which lists the served models
(`LocalServer::inventory`) and reports the window the server runs a model with and the
largest response it writes (`LocalServer::running_model`). Ollama reports the window it
loaded the model with, loading it first; other servers state it in the model's entry of
`GET {base}/models`: the window they enforce as `max_model_len` or
`loaded_context_length`, else the one the model supports as `context_length`,
`context_window`, `max_context_length`, or `top_provider.context_length`, of which the
smallest positive integer counts. `ModelProvider::reported_profile` sizes the profile to
that report: an enforced window caps a larger declared one, a supported window applies
only without a declared one and up to `MAX_REPORTED_CONTEXT_WINDOW_TOKENS`, and an
undeclared response reservation never exceeds the reported limit. Without a report the
declared profile applies, so the 32,768-token default is only a last resort:

```rust
use ag_harness::provider::{ModelConfiguration, ModelProvider};

async fn local_model() -> Result<(), Box<dyn std::error::Error>> {
    let local = ModelConfiguration::new(ModelProvider::OpenAiCompatible, "qwen3:latest")
        .client_from_environment(|name| std::env::var(name))?;
    let server = ModelProvider::OpenAiCompatible
        .local_server(|name| std::env::var(name))?
        .expect("OpenAI-compatible models have a local server");
    let profile = match server.running_model("qwen3:latest").await? {
        Some(running) => ModelProvider::OpenAiCompatible
            .reported_profile(|name| std::env::var(name), running)?,
        None => ModelProvider::OpenAiCompatible
            .declared_profile("qwen3:latest", |name| std::env::var(name))?,
    }
    .expect("OpenAI-compatible models declare their profile");

    Ok(())
}
```

Its requests carry only portable fields plus the quirks local servers need: the schema
is stated in the prompt (with the `json_schema` response format when no tools are
offered), and when answers stay invalid after the corrections a turn that offers tools
falls back to `StructuredOutputMode::ForcedTool`, which also offers a `final_output`
tool whose arguments are the answer, checked like any other; an answer sent beside other
tool calls is dropped so those calls run first. The output bound is sent as the legacy
`max_tokens`, turn instructions join the preceding user message for chat templates that
require alternating roles, reasoning is neither requested nor replayed, and no prompt
cache key or image input is sent. Requests stream and ask for streamed usage with
`stream_options.include_usage`; `with_stream_usage(false)` turns that off for a server
that rejects it. The server must support tool calls. A server that supports more opts in
through `ProviderSpec::openai_compatible(config)` and `ModelClient::from_spec`, such as
`with_image_input(true)` for a vision model or `JsonSchema` structured output for vLLM.

`ModelProvider::OpenAi` serves `OpenAI` models such as `GPT_6_1_SOL` through the
Responses API with `OPENAI_API_KEY` and an optional `OPENAI_BASE_URL` (default
`https://api.openai.com/v1`). Requests are streamed and stateless (`store: false`): each
resends its history, encrypted reasoning from earlier responses is replayed verbatim
while events and transcripts show only its summary text, and output is constrained by a
native JSON Schema format. `declared_profile` returns each cataloged model's documented
window under the default estimator with a 50% margin, as it does for the Qwen flash
models and the DeepSeek, Z.ai GLM, MiniMax, Tencent Hy4 flash, and Gemini 4 models,
which have no fitted estimator. For the Muse and Kimi models it returns the documented
window under an estimator fitted to the provider's reported tokens, and `None` for other
models and the remaining Qwen models, whose hosts declare their own. The Kimi catalog
lists `KIMI_K3_1_PRO` (`kimi-k3.1-pro`) and `KIMI_K3` (`kimi-k3`); Kimi K3.1 Pro shares
Kimi K3's 1M-token window, 131,072-token output reservation, and estimator, and asks for
`json_schema` output on requests without tools. Kimi defaults to
`https://api.moonshot.ai/v1` (override with `KIMI_BASE_URL`). DeepSeek
(`ModelProvider::DeepSeek`, `DEEPSEEK_API_KEY`) serves `deepseek-flash` (V4.1 Flash,
which also reads images) and `deepseek-v4-pro` (V4 Pro) through Chat Completions at
`https://api.deepseek.com` (override with `DEEPSEEK_BASE_URL`), each with a
1,048,576-token window and a 393,216-token output limit. Their catalog prices are
DeepSeek's peak prices; it bills half of them off-peak, which the catalog does not
model, so recorded costs are an upper bound. Z.ai (`ModelProvider::Zai`, `ZAI_API_KEY`)
serves `glm-5.3` (GLM-5.3, text only) and `glm-5.3-flash` (GLM-5.3-Flash, which also
reads images) through Chat Completions at Z.ai's international
`https://api.z.ai/api/paas/v4` (override with `ZAI_BASE_URL`), each with a 1M window,
taken as 1,000,000 tokens, and a 131,072-token output limit. Their catalog prices are
the international endpoint's USD list prices, so recorded costs assume it; the mainland
platform at `https://open.bigmodel.cn/api/paas/v4` has its own accounts and prices. Both
always think, and requests keep their earlier reasoning
(`thinking.clear_thinking: false`). Tencent (`ModelProvider::Tencent`,
`TOKENHUB_API_KEY`) serves `hy4-flash` (Hy4 flash, which also reads images) through
Tencent Cloud TokenHub's Chat Completions API at its international
`https://tokenhub-intl.tencentcloudmaas.com/v1` (override with `TOKENHUB_BASE_URL`),
with a 1M window and 64K output limit read as 1,048,576 and 65,536 tokens. Its catalog
prices are TokenHub's USD list prices; a limited-time notice bills Hy4 inference at half
of them, which the catalog does not model, so recorded costs may be an upper bound.
Gemini (`ModelProvider::Gemini`, `GEMINI_API_KEY`, a Google AI Studio key) serves
`gemini-4-neon` (`GEMINI_4_NEON`) and `gemini-4-carbon` (`GEMINI_4_CARBON`), both of
which read images, through the Gemini API's beta OpenAI-compatible Chat Completions
endpoint at `https://generativelanguage.googleapis.com/v1beta/openai` (override with
`GEMINI_BASE_URL`), each with a 1,048,576-token window and a 65,536-token output limit
that thinking shares. Both always think: Gemini 4 Neon takes efforts up to `xhigh`, so
`max` goes out as `xhigh`, and Gemini 4 Carbon up to `high`. Each step's tool calls
carry thought signatures, which replay to the same model and endpoint only. Their
catalog prices are the Standard paid tier's; `gemini/gemini-4-carbon` is the last
`Role::SMART` candidate. Through a gateway such as OpenRouter, a model named
`google/<model>` has `<model>`'s catalog entry: its profile, output limit, capabilities,
list prices, and efforts. Its `ModelId` and requests keep the configured name. MiniMax
(`ModelProvider::MiniMax`, `MINIMAX_API_KEY`, needs `providers-anthropic`) serves
`MiniMax-M3.1-Flash` (`MINIMAX_M3_1_FLASH`, which reads images) through MiniMax's
Anthropic-compatible Messages API at `https://api.minimax.io/anthropic/v1` (override
with `MINIMAX_BASE_URL`, which may also name the `https://api.minimax.io/anthropic`
root), with a 1,000,000-token window and a 524,288-token output limit. It always thinks,
takes all five efforts, and replays its signed thinking unchanged between MiniMax
models, as Claude's is between Claude models. MiniMax documents no native
`output_config.format`, so its schema always stays in the prompt: it has no
structured-output fallback, rejects `StructuredOutputMode::JsonSchema`, and does not
declare the `structured_output` capability:

```rust
use ag_harness::provider::{GPT_6_1_SOL, ModelConfiguration, ModelProvider};

fn openai() -> Result<(), Box<dyn std::error::Error>> {
    let openai = ModelConfiguration::new(ModelProvider::OpenAi, GPT_6_1_SOL)
        .client_from_environment(|name| std::env::var(name))?;
    let profile = ModelProvider::OpenAi
        .declared_profile(GPT_6_1_SOL, |name| std::env::var(name))?
        .expect("cataloged OpenAI models declare their profile");

    Ok(())
}
```

`ModelProvider::ChatGpt` serves the same Responses API billed to the user's ChatGPT plan
through OpenAI's "Sign in with ChatGPT". Instead of an API key it reads the sign-in
stored in a credential file the host chooses with `ModelConfiguration::auth_file`, else
the one `CHATGPT_AUTH_FILE` names; the harness has no default location. A host writes it
with `ChatGptSignIn::from_environment_with_auth_file(environment, auth_file)` or
`ChatGptLogin`, and `ModelCatalog::from_environment_with_auth_file` catalogs its models
from it. `chatgpt_shared_auth_file(environment)` locates the file that Agentty and
`ag-harness login chatgpt` share: `CHATGPT_AUTH_FILE`, else `auth/chatgpt.json` under
`agentty_data_dir(environment)`, which is `AGENTTY_ROOT` or `~/.agentty`. A host with
its own data directory passes it to `chatgpt_auth_file_in(environment, data_dir)`.
`client_from_environment` fails with `ModelConfigurationError::SignIn` until the user
signs in, and each request refreshes the one-hour access token shortly before it
expires, serializing rotating refreshes across processes with a lock file. Its models
report `openai_chatgpt` as their provider, so resumed sessions keep plan billing.

### Custom providers

`provider::ProviderSpec` describes any OpenAI-compatible Chat Completions, Responses, or
Anthropic Messages provider as data, and `ModelClient::from_spec` serves one of its
models without new code. A specification names its `WireProtocol`, base URL, `Auth`
(none, a bearer key, a named header, or a refreshing `CredentialSource`), extra headers
and query parameters, and request policy: structured-output mode, reasoning mapping,
reasoning-text replay, output-bound field, image input, prompt cache key, and
context-overflow markers. Its `ReasoningFamily` decides which recorded turns its models
replay with their provider reasoning intact after a model switch; other turns replay
their reasoning as short notes. `ProviderSpec::new` starts from the standard request for
the protocol with no optional capabilities, bounding Chat Completions output with the
current `OpenAI` field `max_completion_tokens`; a server that ignores it needs
`with_max_tokens_field(Some(MaxTokensField::MaxTokens))`. Provider quirks, such as that
legacy field or turn instructions joined to the preceding user message
(`with_instruction_placement(InstructionPlacement::JoinPreviousUser)`), are opt-ins that
each Chat Completions preset enables for its provider. Keys are literal values the host
resolved, so the harness reads no environment variables for a specification. The
built-in providers are presets of the same type, such as `ProviderSpec::kimi`, behind
their family's `providers-*` feature, and the `ModelClient` constructors send exactly
what their preset does. A preset serves its configured model under a policy tailored to
it; a custom specification names its model with `ProviderSpec::for_model`:

```rust
use ag_harness::model::ModelClient;
use ag_harness::provider::{Auth, ProviderSpec, WireProtocol};

fn azure_openai() -> Result<ModelClient, Box<dyn std::error::Error>> {
    let spec = ProviderSpec::new(
        "azure_openai",
        WireProtocol::Responses,
        "https://example.openai.azure.com/openai/v1",
    )
    .with_auth(Auth::Header {
        name: "api-key".to_string(),
        value: std::env::var("AZURE_OPENAI_API_KEY")?,
    })
    .with_query("api-version", "preview")
    .for_model("gpt-6-luna");

    Ok(ModelClient::from_spec(spec)?)
}
```

`ProviderSpec::with_retry` sets the specification's `RetryPolicy`. The default, which
every preset keeps, retries a server error (`500`, `502`-`504`) or an overloaded `529`
up to five times and two connection failures, waiting a backoff from one second doubled
up to five with equal jitter, or a longer `Retry-After` (delta-seconds or an HTTP date,
capped at sixty seconds). A stream that drops before any output arrives is sent again;
one that drops after it streamed output never is. A transient failure a provider reports
inside a stream, such as an `error` with code `504` or an `overloaded_error`, is retried
as the status it stands for even after output streamed: the failed response is
discarded, so none of its tool calls run and nothing of it enters history, its streamed
reasoning and message items complete before the `Retrying` event, and the usage it
reported counts toward the request that was sent again. A response that reported no
usage after its output started, whether sent again or cut off for good, is kept in the
request's `CompletionMetadata::discarded_responses` with the characters it had streamed
and counts in `Usage::unreported_discarded_responses`. `with_retried` turns a kind off;
other builder methods set the attempts, delays, caps, and `Jitter`. A spent quota and a
timed-out request are never retried, and cancelling a run stops a pending wait.

A `429` that reports no spent quota is waited out on its own budget: each retry waits
until the reset the response reports (`Retry-After`, a rate-limit reset header, or the
headers a gateway echoes in its JSON error body) plus up to a second, or a backoff
doubled up to thirty seconds when it reports none. One model request waits on rate
limits for at most fifteen minutes in total (`with_max_rate_limit_wait`), of which at
most five on backoff with no reported reset (`with_max_rate_limit_backoff_wait`); a
reported reset past what is left of the total fails the request at once with the reset
in its error. Each wait is a `Retrying` event with its delay, so a host can show why the
run is idle.

The turn report keeps what the retries cost each request:
`ModelRequestActivity::attempts` counts the times it was sent, `1` when it was not
retried, and `ModelRequestActivity::retry_wait` the waits between them, both part of its
`duration`. `ModelRequestActivity::time_to_first_output` is the time from sending the
attempt that answered until its response started streaming text, reasoning, or a tool
call, and `None` for a response that arrived as one body. All three are read from the
response's `CompletionMetadata`, which a custom `Model` sets with
`CompletionMetadata::with_delivery`; they are `None` without it and in reports stored
before they were measured. A request that failed without a response has no entry in the
report: its `ModelError::attempts` and `retry_wait`, which `RunError`, `HarnessError`,
and the `ModelRequestFailed` lifecycle event repeat, say how often a built-in provider
sent it before its retries ran out.

The provider name, here `azure_openai`, is what telemetry, persisted sessions, and
provider errors record, and a built-in provider name keeps its built-in
`ReasoningFamily` unless `ProviderSpec::with_reasoning_family` replaces it.
`ModelClient::from_spec` runs `ProviderSpec::validate` and fails with
`ProviderSpecError::Invalid`, naming the field, for a specification no request can be
sent with: a base URL that is not an absolute `http(s)` URL without credentials or a
query, or that is plain `http` beyond loopback with an `Auth` other than `Auth::None`, a
blank key, an invalid header or one the harness sets itself, a blank effort name or
overflow marker, or an option its protocol cannot express. It fails with
`ProviderSpecError::MissingModel` for a specification that names no model. Header and
query values are sent as secrets: debug output and errors never print them, nor
credentials or a query in the base URL, and requests follow no redirect.
`ModelClient::from_spec` declares no context profile, even for a preset whose
constructor, such as `ModelClient::kimi`, attaches the catalog's, so hosts set the
budget explicitly.

### Claude through the Anthropic Messages API

`ModelProvider::Anthropic` serves the cataloged Claude models (`CLAUDE_FABLE_5_2`,
`CLAUDE_OPUS_5_5`, `CLAUDE_SONNET_5_5`, and `CLAUDE_HAIKU_5_5`) with `ANTHROPIC_API_KEY`
and an optional `ANTHROPIC_BASE_URL` (default `DEFAULT_ANTHROPIC_BASE_URL`), which takes
the versioned URL or, as Anthropic's SDKs read it, the origin alone, to which
configuration appends `/v1`. Each declares its documented 1,000,000-token window and
128,000-token output limit, and built-in prices with Anthropic's cache-read and 5-minute
cache-write rates. Claude Haiku 5.5 also declares its fivefold prices for a prompt over
100,000 tokens (`Pricing::with_long_context`), which `Cost::of` applies per request:

```rust
use ag_harness::model::ModelClient;
use ag_harness::provider::{CLAUDE_OPUS_5_5, ModelConfiguration, ModelProvider};

fn claude() -> Result<ModelClient, Box<dyn std::error::Error>> {
    Ok(ModelConfiguration::new(ModelProvider::Anthropic, CLAUDE_OPUS_5_5)
        .client_from_environment(|name| std::env::var(name))?)
}
```

`ModelClient::anthropic` builds the same client from an `AnthropicConfig` (the API key,
a base URL, and the model). Underneath, `WireProtocol::AnthropicMessages` serves Claude
models and `ProviderSpec::anthropic` presets it, sending the key as `x-api-key` beside
the protocol's `anthropic-version: 2023-06-01` header, which `ProviderSpec::with_header`
can replace. Serve an uncataloged Claude model or a gateway with
`ModelClient::from_spec`, declaring its context profile with a `ModelRegistry`
registration's `ModelCapabilities` (see "Model catalog" below) and its prices with
`catalog::ModelSpec::with_pricing`.

Requests stream, so thinking, text, and tool arguments arrive as `ItemDelta` events, and
mark the tools, `system` blocks, and latest message as prompt-cache breakpoints
(`ProviderSpec::with_cache_breakpoints(false)` turns that off). Context reductions never
alter the signed thinking of the round a tool loop continues. Structured output states
the schema in the system prompt (`StructuredOutputMode::Prompt`) and validates the
answer locally, because native `output_config.format` made Claude Opus 5.5 loop inside
long JSON strings; a turn falls back to native output for one last attempt when prompted
answers stay invalid after the corrections, and back to the prompt when a native answer
repeats itself. `ModelClient::with_structured_output` or
`ProviderSpec::with_structured_output` selects native `StructuredOutputMode::JsonSchema`
per model instead. `StructuredOutputMode::ForcedTool` reads the answer from a
`structured_output` tool call, for models or schemas native output rejects. It forces
that tool only for a specification without a reasoning mapping, since thinking, which
current Claude models do by default, forbids a forced tool. A reasoning effort turns on
summarized adaptive thinking for the models that take one. Signed `thinking` and
`redacted_thinking` blocks are recorded and replayed verbatim in their original place on
later requests, and earlier turns replay with their turn instructions as first sent
(`Model::replays_turn_instructions`), because the newest Claude models drop or reject
signed thinking after an edited earlier message. Context reductions that clear or elide
earlier rounds still edit history. Where Anthropic enforces the check, a replay after
such an edit fails with a `400` unless the request sets
`thinking.block_binding.prefix_mismatch_behavior: "drop_block"` under the
`thinking-binding-controls-2026-08-01` beta, and setting it opts an unenforced account
into the check. The preset therefore sets it on every request that sends thinking only
for the models Anthropic enforces for every account (Claude Fable 5.2, Mythos 5.1 and
5.2). For the models it enforces only for accounts created on or after 2026-08-31
(Claude Fable 5.1, Opus 5.5, Sonnet 5.5, and Haiku 5.5), requests leave it unset, so
older accounts keep earlier thinking, and a request rejected for an invalidated block is
sent once more with it. Either way the API then drops that thinking for the request, so
long sessions can lose it. A request without an effort that replays thinking sends the
thinking object only for the models that run the check. Every Claude model shares one
reasoning family, and a switch to another provider carries that reasoning as a short
note. The API requires an output bound, so a request sent without a generation or
harness-sized bound sends `max_tokens` 38,400, the capped output limit, for a cataloged
model through `ModelClient::anthropic`, and otherwise 16,000
(`ProviderSpec::with_fallback_max_tokens`). Usage counts cache reads and cache writes as
input, and `Usage::cache_write` reports the writes. A `max_tokens` or `pause_turn` stop
returns a truncated response, a `refusal` stop fails as an incomplete response, a
`model_context_window_exceeded` stop or a "prompt is too long" `400` as a context
overflow, and an HTTP `529` as `ErrorKind::Overloaded`.

`ModelProvider::pricing` returns each per-token model's list prices as
`catalog::Pricing` in integer micro-USD per million tokens, and
`ModelProvider::capabilities` its image, reasoning, native structured output, and tool
support. `ModelProvider::cost_tier` derives each cataloged model's `CostTier` from those
prices (`Cheap` up to $2.50 per million output tokens, `Premium` from $15, `Standard`
between), with `Plan` for every ChatGPT plan model, so a host can route simple tasks to
a cheap model. An OpenAI-compatible server's price depends on where it runs:
`ModelProvider::cost_tier` returns `None` for it, as for an uncataloged model, and
`ModelProvider::cost_tier_at(model, base_url)` returns `Local` for a local or
private-network endpoint and `None` for a hosted one, such as OpenRouter.
`ModelProvider::trains_on_prompts` flags tiers, such as `muse-spark-1.3-contributor`,
that let the provider train on requests:

```rust
use ag_harness::provider::{CostTier, ModelProvider, QWEN3_8_FLASH};

assert_eq!(
    ModelProvider::Qwen.cost_tier(QWEN3_8_FLASH),
    Some(CostTier::Cheap)
);
```

### Model catalog

A `ModelCatalog` lets a host select models by identifier, role, or capability. Each
`catalog::ModelSpec` records a model's provider, context profile, output limit,
`Capabilities`, optional `Pricing`, and optional concurrency limit. Harnesses built with
`HarnessBuilder::catalog` share each model's `max_concurrency` across all their sessions
and runs: it limits model requests in flight, not runs, a request reserves budget only
once it holds a permit, and a cancelled request releases its permit. A `Role` is an open
set (`Role::SMART`, `CHEAP`, `FAST`, `VISION`, or any `Role::new("review")`) mapped to
ordered candidates; `CatalogBuilder::require` sets the capabilities every candidate of a
role must have (`Role::VISION` requires image input), and `ModelSelector::Require` picks
the first candidate with further needed capabilities. `ModelCatalog::from_environment`
catalogs every built-in model whose provider the environment configures, keyed
`provider/model`, except tiers that train on prompts. Its default role candidates,
documented on `ModelCatalog`, are only models with a declared context profile;
`into_builder` changes them, and `CatalogBuilder::pricing` sets host prices:

```rust
use ag_harness::Harness;
use ag_harness::catalog::{Capabilities, ModelCatalog, ModelSelector, Role};

fn vision_harness() -> Result<Harness, Box<dyn std::error::Error>> {
    let catalog = ModelCatalog::from_environment()?;
    let vision = catalog.resolve(&ModelSelector::Require {
        role: Role::SMART,
        needs: Capabilities::NONE.with_image_input(true),
    })?;

    Ok(Harness::builder().model(vision.model()).build()?)
}
```

The catalog is optional. `HarnessBuilder::catalog` with `model_selector` (default
`Role::SMART`) resolves the model at build time; an explicit `model` replaces the
catalog, and setting `model` together with `model_selector`, `summary_model_selector`,
or `delegate_model_selector` fails the build. When the model comes from the catalog, the
catalog also resolves the summary model, which writes compaction checkpoints and in-turn
round summaries: `summary_model_selector`, or by default the first `Role::CHEAP` model
with structured output that the session model's provider serves, so session content
stays with that provider, and that has prices when the session model has them. Host
models share a provider only when both report metadata naming the same provider. The
summary model must have structured output and accept the summary schema, or the build
fails. Summaries stay on the session model when nothing else resolves. An explicit
`context_estimator` sizes the summary model too, and an explicit `context_budget` does
unless the summary model's own profile declares a smaller one; otherwise its own profile
sizes it. It asks for low reasoning effort only when it declares reasoning. A round
summary that does not fit the summary model's budget goes to the session model. A
request the summary model answers is priced at its own `Pricing` and summed into the
run's cost, reserves its own estimate from the run's budget ledger, takes a permit of
its own `max_concurrency`, and counts toward `RunLimits` like any other request. A run
with any request answered by an unpriced model reports no cost, so a selected summary
model without prices leaves the runs it summarizes in unpriced. Each
`ModelRequestCompleted` event and `ModelRequestActivity` names the cataloged model that
answered it, with its own cost.

A harness built from a catalog records no model registration, so its durable sessions
resume only on harnesses that record none, never through `Harness::from_registry`. Give
it `registration_revision` to record the selected entry as a registration keyed by its
`ModelId`, and register the entries a host resumes or switches sessions to with
`ModelRegistry::register_catalog_entry` under the same revision. Entries without a
context profile cannot be registered, so the example skips them:

```rust
use std::sync::Arc;

use ag_harness::Harness;
use ag_harness::catalog::{ModelCatalog, ModelSelector};
use ag_harness::model::ModelRegistry;

fn registered_catalog() -> Result<(Harness, ModelRegistry), Box<dyn std::error::Error>> {
    let catalog = Arc::new(ModelCatalog::from_environment()?);
    let harness = Harness::builder()
        .catalog(Arc::clone(&catalog))
        .registration_revision("config-v1")
        .sqlite("harness.db")
        .build()?;
    let mut models = ModelRegistry::new();
    for spec in catalog.specs().filter(|spec| spec.profile().is_some()) {
        let entry = catalog.resolve(&ModelSelector::Id(spec.id().clone()))?;
        models.register_catalog_entry(&entry, "config-v1")?;
    }

    Ok((harness, models))
}
```

Both record the key and revision a manual `register` with an equal `ExecutionIdentity`
records, and the tool calls, image input, and profile of the entry, so sessions recorded
on either resume on the other, and `Harness::from_registry` over a catalog registration
resumes sessions created by the catalog harness. A catalog registration also keeps its
entry's prices, `max_concurrency`, and output limit through `from_registry` and
`switch_model`. A harness given an explicit `model` cannot record one.

A harness built by `Harness::from_registry` has no catalog to resolve a summary model,
so it summarizes on its own model until `Harness::set_summary_model` names a catalog
entry for it. That entry must have structured output and accept the summary schema, or
the call fails and keeps the previous choice; it is sized, priced, and limited like a
selected summary model. The choice is not part of the recorded registration, so sessions
resume with or without it. `switch_model` drops it, and `Session::set_summary_model`
chooses one for the new model.

Built-in and specification-defined clients call `ag-router` for provider transport and
schema validation. Hosts can also use `ag-router` directly for structured chat calls
without a harness. Implement the `model::Model` trait to bring a provider whose wire
protocol no `ProviderSpec` describes into `ag-harness`.

`model::ModelRegistry` selects models by stable host keys with declared capabilities:

```rust
use ag_harness::Harness;
use ag_harness::model::{ModelCapabilities, ModelProfile, ModelRegistry};
use ag_harness::provider::{MUSE_SPARK_1_3, ModelConfiguration, ModelProvider};
use ag_harness::recovery::ExecutionIdentity;

fn review_harness() -> Result<Harness, Box<dyn std::error::Error>> {
    let mut models = ModelRegistry::new();
    models.register(
        ExecutionIdentity::new("review-model", "config-v1")?,
        ModelConfiguration::new(ModelProvider::Muse, MUSE_SPARK_1_3)
            .client_from_environment(|name| std::env::var(name))?,
        ModelCapabilities::new(ModelProfile::new(1_048_576).with_estimate_margin(131_072, 18))
            .with_image_input(true)
            .with_tool_calls(true),
    )?;

    Ok(Harness::from_registry(&models, "review-model")?)
}
```

- Capabilities are host declarations, not detection. The required `ModelProfile`
  declares the model's context window, reserved tokens, and estimator; registration
  derives the `ContextBudget` from it and rejects a profile that leaves no input
  capacity. The budget bounds replayed history as above and fails before any provider
  call when mandatory content cannot fit. `TurnReport::history` says what was replayed
  or dropped.
- `session.switch_model(&models, key)` changes the model of an idle session. It rejects
  tool or image history the target cannot replay with
  `SessionError::UnsupportedModelHistory`. Reasoning from a model of another reasoning
  family (`OpenAI` and `ChatGPT`-plan models share one) is replayed to the new model as
  short `[harness]` notes: as reasoning when the new model replays reasoning text, or as
  assistant text otherwise; tool calls keep their ids, arguments, and results. The
  stored history is unchanged, so switching back replays it natively. Every switch,
  including one between models of the same provider, loses the provider's prompt cache.
  `session.compact()` stores a schema-validated summary of the oldest uncovered turns
  that fit, which later turns replay first; call it again to cover the rest. It runs on
  the harness's summary model, and `session.compact_with(selector)` runs it on the model
  the selector resolves from the harness's catalog instead. A selector naming a model
  other than the session or summary model starts that model's calibration afresh on
  every call, so its sources are sized by its raw estimator. The checkpoint records the
  model that wrote it. A switched session compacts and summarizes on its registered
  model, and runs unpriced unless that model was registered from a catalog entry.
- `context_policy(ContextPolicy::auto_compact())` compacts automatically. By default
  (`ContextPolicy::Evict`) history that outgrows the weight left for it is re-projected
  and its oldest turns are evicted. With `auto_compact()` (90 percent) or
  `auto_compact_at(threshold_percent)`, a turn whose uncovered history passes that
  share, or whose replayed history already leaves out turns no checkpoint covers, first
  runs the same compaction on the summary model, leaving the newest turn uncovered, and
  then admits the turn against the new checkpoint. One compaction covers what its source
  holds, so a long uncovered history can take one compaction per turn until the
  checkpoint reaches the replayed history. If compaction fails or history still does not
  fit, the turn evicts as before, and after a failure the session waits a growing number
  of turns before trying again. The store keeps that backoff with the session and a
  handle reads it when it resumes, so a handle resumed for each turn honours it, while a
  live handle does not see another handle's. A successful automatic compaction or
  `Session::switch_model` clears it; a manual `compact()` or a changed summary model
  leaves it. A streamed run reports each attempt as `RunEventKind::Compacted`, whose
  `CompactionOutcome` is `Compacted`, `NothingToCover`, or `Failed`. Compaction requests
  lead the `TurnReport` as `ModelRequestPurpose::Compaction`, belong to the turn's
  lifecycle turn, reserve from the run's budget ledger, and count toward its limits and
  usage, even when the run is cancelled during compaction. They may spend all but one of
  the run's model requests and half its tokens; the ledger refusing a request, the
  wall-clock limit, or a store failure fails the turn rather than the compaction, except
  that a backoff the store refuses to keep fails nothing.
- Resuming with another registration fails with `SessionError::RegistrationMismatch`,
  which names the stored registration so a host can resume with it and switch.
- Bump the registration revision whenever configuration or credentials scope changes.
  Never put secrets in it. A revised `ModelProfile` alone needs no new revision: it only
  shapes how new requests are fitted, while a new revision would strand stored sessions.
  Sessions switched to a registration adopt its budget and estimator.

Built-in clients are forgiving of weak and local models. They drop the
`<think>…</think>` reasoning that leads an answer, from structured and text answers
alike. They accept JSON wrapped in Markdown fences or prose when the embedded object
parses and validates. Under a schema whose only required property is `answer`, a plain
text reply becomes `{"answer": <reply>}` when that validates, unless the reply attempts
a JSON object. Anything else fails with `ModelError::InvalidJson` or
`ModelError::SchemaViolation`, which the turn corrects. Requests time out after three
minutes and retry under the provider's `RetryPolicy`. A provider rejection of input
beyond the model's window reports `ModelErrorType::ContextOverflow`
(`ModelError::is_context_overflow`); custom models report it with
`ModelError::context_overflow`.

## Errors

Use `RunError::from` for a turn's `TurnError`, `SessionError`, or `ModelError`, and
`HarnessError::from` for session operations and build-time errors. Both classify by one
`ErrorKind` and `is_retryable()`, keep the original message and source chain, and return
the original error through `get_ref()` and `into_inner()`. Only `RateLimited` (`429`),
`Overloaded` (`500`, `502`-`504`, `529`), `Transport`, and `Busy` (including a locked or
saturated store) are retryable; a retryable provider failure also carries its
`Retry-After` (delta-seconds or an HTTP date) as `retry_after()`, capped by the
provider's `RetryPolicy`, by default at sixty seconds, or for a `429` the time until its
rate limit resets, uncapped. A spent quota (`402`, or a `429` with OpenAI's
`insufficient_quota` or Kimi's `exceeded_current_quota_error`) is `QuotaExceeded`, not
retryable, and not retried internally; `401`/`403` are `Auth`. `400`, `404`, `409`,
`413`, and `422` are `InvalidRequest`: the provider rejected the request itself, so
resending it fails the same way. Custom models report the same classes with
`ModelError::provider` and `ModelError::quota_exceeded`; a failure reported through
`ModelError::request` is `Other`.

Each detailed error reports its classification itself through `kind()`: `TurnError`,
`SessionError`, `ModelError`, and `BashError`; the conversions only delegate to it.
`HarnessError` also converts from `ToolSetError`, `ComparisonBaseError`, `CatalogError`,
`ModelMetadataError`, and `ProviderSpecError` as `Config`, and from `ChatGptSignInError`
as `Auth`, `Transport` for a sign-in not finished in time, or `Config` (including a
token HTTP client that cannot be built); `RunError` converts from `SettlementError`.
Sessions store the same `ErrorKind` a failed or interrupted turn reported, so
`TurnRecord::error`, `recovery::HostTurnStatus`, and
`LifecycleEventKind::TurnFailed::kind` read the kind the live run returned.
`TurnErrorType` is only the telemetry label (`error.type`); it agrees with the kind,
only coarser. The exception is a turn whose failure could not be recorded: `TurnFailed`
keeps the turn's own label but reports the `Store` kind the returned
`SessionError::TurnPersistence` carries.

## Stores

SQLite is the default (`Harness::database`, or `store::SqliteStore` explicitly).
`store::MemoryStore` gives resumable sessions within one process. Share one store
between harnesses as an `Arc<dyn store::SessionStore>` passed to `HarnessBuilder::store`
or `Harness::store`. `SessionStore` is sealed: its lease, journal, and record operations
are internal, so these two are the only implementations.

## Observability

`Harness::with_lifecycle_observer` receives turn, model, and tool events that never
contain prompts or output. `lifecycle::LifecycleMetrics` and
`lifecycle::LifecycleTraceObserver` export them to OpenTelemetry. Turn spans nest under
the caller's OpenTelemetry context, including for `.start()`ed turns.
`LifecycleTraceObserver::with_tool_attributes` repeats attributes a host derives from
the turn's context, such as run identity, on its `execute_tool` spans. A failed turn's
`LifecycleEventKind::TurnFailed` carries the `TurnReport` of what it did before failing:
its reported requests, tool calls, and counts.
`LifecycleEventKind::ModelRequestCompleted` carries the request's `Cost` at the
answering catalog model's prices, unless the model is unpriced or the provider omitted a
count, whether that cost is an upper bound because cache reads were priced at the input
price, and that model's context window; `chat` spans export them. Each fitted request
reports the calibrated capacity it was fitted into (`budget_weight`) and its weight
before (`unreduced_weight`) and after (`estimated_weight`) reduction.

## Features

The [README](../README.md#features) lists what each feature enables. Any provider
feature builds the `provider` module, `ModelClient`, and `ProviderSpec` with
`ModelClient::from_spec` for every wire protocol, and `ModelCatalog::from_environment`
with every cataloged provider's entries. Each `ProviderSpec` preset needs its family's
feature. `ModelProvider::is_enabled` reports whether the build includes a provider's
family; a client whose family is off fails with
`ModelConfigurationError::ProviderDisabled` before any credential is read, and
`ModelCatalog::from_environment` skips it. Without `native-sandbox`, `BashConfig::new`,
`BashConfig::native`, `HarnessBuilder::sandbox`, and `sandbox::dispatch` are absent and
Bash requires `BashConfig::for_executor`. Without `sqlite`, durable sessions require
`Harness::store`. Features are additive: error enums whose variants depend on them are
`#[non_exhaustive]`.

## API stability

Public enums are `#[non_exhaustive]`, and so are the struct variants of events, reports,
and errors the crate builds (`RunEventKind`, `LifecycleEventKind`, `ToolActivity`,
`TurnError`), so match them with a wildcard arm and `..`. Records the crate builds, such
as `CommandRecord`, `WriteRecord`, and `CompletionUsage`, gain fields through `with_`
setters or accessors; `ModelError` variants stay open for custom models to construct,
and provider `XxxConfig` structs stay open for hosts to fill in.

### Upgrading from 0.20

The release that removes the deprecated items below is a minor version bump.

| Removed                                                         | Use instead                                                                                   |
| --------------------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| `Tool`, `ToolPolicy`, `Harness::allow`                          | `ToolSet::empty().with_read()` (and so on) passed to `Harness::tools`                         |
| `HarnessBuilder::allow`                                         | `HarnessBuilder::tools` with a `ToolSet`                                                      |
| `TurnOptions::new(output, policy)`                              | `TurnOptions::from_output(output).with_tools(set)`                                            |
| `TurnOptions::tool_policy`                                      | `TurnOptions::tools`                                                                          |
| `RunRequest::tool_policy`                                       | `RunRequest::tools`                                                                           |
| `MalformedArguments::tool`                                      | `MalformedArguments::name`                                                                    |
| `SessionError::{Migration, QueryContext}`                       | `SessionError::Store`: match `HarnessError::kind`, or downcast its source                     |
| Positional `CompletionUsage::new` and `CompletionMetadata::new` | `CompletionUsage::default()` or `CompletionMetadata::new(finish_reason)` with `with_` setters |
| `ModelCapabilities { .. }` literals                             | `ModelCapabilities::new(profile)` with `with_image_input`, `with_tool_calls`                  |
| Implementing `store::SessionStore`                              | No replacement yet: use `MemoryStore` or `SqliteStore`                                        |
