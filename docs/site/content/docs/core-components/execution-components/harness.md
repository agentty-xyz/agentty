+++
title = "Harness"
description = "How harnesses run the agent loop, reach the LLM, and report activity."
weight = 3
+++

A harness runs the agent loop: it combines context, calls models, executes tools, and
decides when to continue or finish. `ag-agent` implements the runtime's adapter
contracts for every harness and owns transport details, provider flags, and provider
resource cleanup.

## Connections

```mermaid
flowchart LR
  R[Agent Runtime] -->|adapter contract| A[ag-agent adapters]
  A -->|CLI or app server| E[External agent tools]
  A -->|in process| N[ag-harness]
  E -->|own model integration| L[LLM]
  N -->|ModelClient through ag-router| L
  A -.->|activity, events, and result| R
```

## Harness Kinds

External agent tools provide the loop for CLI and app-server providers. `ag-harness`
provides a Rust implementation that `ag-agent` runs in process for `AgentKind::Harness`
when the host configures its native transport, as Agentty always does. Without that
configuration, harness work fails before execution. A native run is charged, before it
starts, as one call of the request's
[provider-call budget](@/docs/core-components/execution-components/run-worker.md#admission-and-budgets).
Its adapter decides each failed turn from the harness `ErrorKind`: a cancelled run is
reported as stopped, and a retryable kind is noted as possibly temporary, with the
provider's requested wait when present. The adapter does not replay the turn, which
would repeat its tool effects. While the harness waits to send a model request again, as
it does until a provider's rate limit resets, the session's progress says so:
`Rate limited · retrying in 23s`. Once the wait is over it reads
`Waiting for the model`. See [Harness Design](@/docs/harness/design.md) for its
component contracts.

## LLM

The LLM is the model invoked by the harness for reasoning and generation. It does not
schedule Agentty runs or execute tools itself. `ag-harness` separates model access
behind its `ModelClient` contract and uses `ag-router` for built-in provider chat
requests; external harnesses manage their own model integrations.

## Observed Activity

`TurnEvent::Activity` carries tool and explicit skill lifecycle snapshots through the
worker stream. Call identity combines an attempt ID with the provider operation ID, so
retries and protocol repairs remain distinct. Unfinished calls settle as interrupted
when their attempt ends; this does not imply tool rollback.

Each snapshot carries `ActivityFacts` where the provider reports them: the target path,
query, or command on one line, a read's line range, an edit's line counts, the duration,
a command's pipeline statuses and signal, and why a call failed, as a typed cause and
the provider's first line of explanation. Reads, searches, and listings have their own
kinds. `ActivityEvent::outcome` decides the state to show: a completed command whose own
exit status is nonzero, judged by the first failing stage of its final pipeline, or that
a signal terminated, failed. An upstream stage that `SIGPIPE` ended, as in
`git log | head`, does not count, and a search that exits with 1 found nothing and stays
completed. Native session turns build these snapshots from the run's event stream,
ordered with its streamed output.

Codex, Claude, and Antigravity adapters publish activity independently of telemetry.
Only explicit Claude `Skill` calls identify skill usage. Input and output previews are
bounded, stripped of terminal control characters, and transient: they are excluded from
provider replay and telemetry export. Each attempt and each turn retain a bounded number
of calls, so these are observations, not an exhaustive audit log. Utility callers may
supply `OneShotRequest::activity_tx` through `RunClient::submit` to receive the same
events, including repairs. Hosts own persistence and rendering.

## Context Compaction

`TurnRequest::context_compaction` decides whether a native turn compacts its durable
history (`ContextPolicy::auto_compact`) or evicts it. Agentty compacts its own session
turns and keeps task agents, graph nodes, and assist turns on eviction, since no
transcript shows their notices. `ContextCompaction::Automatic` carries the summary
model, Agentty's Default Fast Model on a Harness session; the adapter sets it with
`Harness::set_summary_model`, or `Session::set_summary_model` after a model switch, only
when it resolves to another ready harness model with structured output, and otherwise
logs why and lets the session's model summarize. The summary model is not part of the
recorded registration, so sessions recorded before or without it resume unchanged.
Compaction requests run inside the turn's harness run, so they stay on the Run Worker,
Agent Runtime, Harness, LLM path, count toward the turn's usage, and are priced at the
summary model. A failed summary request never fails the turn, which evicts the oldest
turns instead; the run's budget ledger refusing a request, its wall-time limit, and
session store failures still fail it. The adapter reports a published checkpoint or a
failed summary as `TurnEvent::Notice`, which the host saves as a transcript notice
before the turn's answer and leaves out of provider replay; a compaction with nothing to
cover reports none.

## Delegation

`TurnRequest::delegation` is experimental and `Delegation::Off` unless a headless run
passes `--delegate`; Agentty then sets it on the chat turns of that run's session, in
that process only, and stores nothing. Utility prompts and task, graph, and assist turns
never delegate. `Delegation::On` makes a native turn offer the harness `delegate` tool
with its default bounds; other adapters ignore it. The headless run checks only that a
named `model` is an available harness model. The adapter decides the rest: it must be a
cataloged model of the session model's provider, and the harness requires the same
endpoint and, under a priced session model, prices; otherwise the adapter fails the turn
before its first request, naming the model and the reason. It sets the model with
`Harness::set_delegate_model`, or `Session::set_delegate_model` after a model switch,
each time it opens the session. When the harness drops a named model after a switch, the
adapter reports `TurnNotice::DelegateModelDropped`, which the host saves as a context
warning in the transcript. A child's requests run inside the turn's harness run, so they
stay on the Run Worker, Agent Runtime, Harness, LLM path and count toward the turn's
usage under the model that answered them, without a context fill. The call is one
activity row with its question, how the answer was checked, and the child's request and
tool-call counts; the child's own requests and tool calls add no rows and no streamed
output.

## Tool Environment

`TurnRequest::tool_environment` carries variables the host chooses for the turn's tool
commands, such as a graph writer's
[build job caps](@/docs/agents/backends.md#build-job-caps); one-shot requests carry
none. External adapters set them on the provider process, whose tool commands inherit
it, and Codex also through `shell_environment_policy.set`. In-process `ag-harness` turns
grant them to `bash` with `BashConfig::with_reserved_environment`, in place of host
values of the same names. Up to eight such values sit beside the 64 host grants without
counting against them, so a writer turn grants the same host variables as a chat turn; a
value the harness rejects, such as one past the environment size bound, is skipped as a
host value would be.

## Comparison Base

`TurnRequest::base_commit` names the commit an in-process `ag-harness` turn's `read`
diffs compare against. Agentty sets it to the commit the session branch forked from its
base branch, or, for a graph node in a task worktree, to the commit that worktree
recorded when it started, so commits that land on the base branch later never show up in
the session's diff. The adapter validates it in the turn's repository and pins it as the
run's `ComparisonBase`; a base that names no commit there leaves the turn without
comparisons instead of failing it. Rebase-assist turns, which run while the base is in
flux, carry none, and external agents ignore it.

## Streamed Output

`TurnEvent::Output` carries the model output an in-process `ag-harness` session turn
streams. Items start, receive fragments, and complete with authoritative text. The
validated final answer names the message it replaces, and the items of a discarded
response, or items a run left unfinished, are dropped. External agent adapters emit none
and keep showing answers when the turn completes. Like activity, the output is transient
session content: hosts render it and never persist, replay, or export it.

## Sandbox Notices

`TurnEvent::Notice` also carries what an in-process `ag-harness` session turn reports
about the native sandbox its `bash` commands run in: that commands run without it, with
user-facing remedy text, that they ran in it, or that a sandboxed command likely hit a
sandbox denial. The host shows the warning as soon as it arrives, once per change of the
sandbox state, a note when the sandbox works again after a warning, and the denial hint
once per turn, and leaves them all out of provider replay. Notices are advisory; no
layer reruns a command outside the sandbox because of one. One-shot utility runs report
no notices, because `OneShotSubmission` carries none, so they refuse to run commands
where the sandbox cannot run, failing with its remedy.

## Commands Outside the Sandbox

`TurnRequest::sandbox_escapes` decides whether a harness session turn's model may ask to
run a `bash` command outside the sandbox, giving a reason, and which exact commands the
user already approved. The adapter answers the harness's approval requests without
waiting on the user: an approved command runs outside the sandbox, and any other request
is refused with feedback, and its command and reason come back as a
`SandboxEscapeRequest` question ahead of the model's own questions, so the question
limit drops the model's questions first. The host records the user's approving answer,
for the next turn or for the rest of the session, before the reply turn starts, and
passes the approved commands with each later session turn. Utility runs, graph nodes,
and task agents get `SandboxEscapes::Unavailable`, because no question reaches the user
from them.

## Host Commands

Hosts run the commands they start on their own behalf over content that commands could
have written, such as the repository's commit hooks, through `SessionCommandClient`,
which `RuntimeConfig::session_commands` returns; they involve no model, so they skip
turn admission, as
[Execution Boundary](@/docs/core-components/execution-components/execution-boundary.md#supporting-boundaries)
says. A session-scoped command runs in the same sandbox as that session's commands, and
its output carries the sandbox state as a notice, which the host shows like a turn's. A
workspace-scoped command, such as a hook in the project checkout, runs in a utility
prompt's sandbox and is refused where the sandbox cannot run.

## Session Transcripts

Hosts read a session's settled turns, for display only, through
`SessionTranscriptClient`, which `RuntimeConfig::session_transcripts` returns. It opens
the session's harness database with `SqliteStore::transcript`, without a model or turn
admission, and returns no turns for a session that never ran a harness turn. Opening the
database can apply pending migrations, and the read first settles turns whose lease
expired as interrupted, so it may write and wait on the database; hosts run it off their
foreground task. A turn that failed on a model request carries the request's attempts
and the time it waited between them, when the harness recorded them.

## Agentty Integration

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
- Harnesses read [instruction files](@/docs/harness/design.md#instruction-files), with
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

## Proposed: Agentty as the Meta-Harness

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
    [subagent experiment](@/docs/harness/design.md#proposed-experiment-subagents-in-one-runtime)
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
