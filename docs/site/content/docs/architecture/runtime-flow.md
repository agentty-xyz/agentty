+++
title = "Runtime Flow"
description = "Event handling, session execution, background work, and recovery."
weight = 2
+++

<a id="architecture-runtime-flow-introduction"></a> Agentty keeps terminal interaction
separate from session execution and external work. This page explains their
coordination: who owns each step, which channel carries it, and what order and recovery
it guarantees. A component's own behavior lives on its component page and in source
module documentation.

<!-- more -->

## Architecture Goals

<a id="architecture-runtime-flow-goals"></a>

- Keep domain logic independent of infrastructure and rendering.
- Run external work asynchronously behind testable boundaries.
- Isolate session changes in Git worktrees.
- Route all model work through workers and runtime contracts.

## Workspace Map

See [Module Map](@/docs/architecture/module-map.md) for crate and layer ownership, and
[Execution](@/docs/core-components/execution-components/execution-boundary.md) for the
model execution contract.

## Main Runtime Flow

<a id="architecture-runtime-flow-main"></a> Startup acquires exclusive ownership of the
Agentty root before opening storage and recovering operations. The OS lock remains held
for the application lifetime, preventing another instance from recovering live work.

```mermaid
flowchart TD
  Startup --> RootLock[Acquire root lock]
  RootLock --> Storage[Open storage and recover]
  Storage --> App[Load application state]
  App --> Events[Receive events]
  Events --> Reduce[Apply state changes]
  Reduce --> Draw[Render snapshot]
  Draw --> Events
```

<a id="architecture-runtime-flow-notes"></a> The foreground loop drains bounded batches
of application and terminal events, renders an immutable snapshot, and waits for more
work. It owns presentation state and render caches. Event-driven refresh is primary;
periodic polling recovers from missed updates.

Session creation reserves an identity and captures project settings before opening the
composer; background setup prepares the worktree without blocking input. Saved prompts
stay recoverable until execution start, transcript persistence, and prompt
acknowledgment commit together. Before each turn, the host resolves the session's
[Env](@/docs/core-components/durable-components/env.md) after earlier branch effects
finish and validates worktree isolation. Cancellation coordinates setup and cleanup so a
late preparation result cannot revive canceled work.

Startup uses the launch repository and loads saved projects without validating their
checkouts. Project discovery runs only after the user accepts the suggestion, and saved
checkouts are validated when opened.

<a id="architecture-runtime-flow-headless"></a> A
[headless run](@/docs/usage/headless-runs.md) starts in its `--project` instead and
replaces the terminal loop with its own foreground consumer. It reduces app events and
session commands, refreshes sessions on a tick as the terminal loop does, and drives its
session through the session API. It treats a message as settled only when the stored
status is Review or Question, no progress line or queued work remains, and no focused
review is preparing or running. It stops waiting for a running operation only when that
operation [stopped reporting](@/docs/usage/headless-runs.md#stalled-work): the store
judges its heartbeat on the clock that writes heartbeats, so a clock jump does not end a
run.

<a id="architecture-runtime-flow-auth-login"></a> `agentty auth login` and
`agentty auth logout` build no `App`: they take the Agentty root, open the database, and
run the `Platform` tab's sign-in and sign-out from `app/platform_sign_in.rs`, so a
sign-in either one saved is the other's.

## Data Channels

<a id="architecture-runtime-flow-channels"></a>

| Channel                 | Carries                                      |
| ----------------------- | -------------------------------------------- |
| Terminal events         | Keyboard and terminal input                  |
| `AppEvent` bus          | Background results for the reducer           |
| Session runtime mailbox | Programmatic lifecycle requests and replies  |
| `TurnEvent` stream      | Transient progress, output, process identity |
| Shared session handles  | Live transcript, status, and queued work     |
| Session-change revision | Coalesced refetch signal for remote clients  |

Workers and handles survive project switches; project reloads replace display snapshots,
not execution ownership.

<a id="architecture-runtime-flow-project-pages"></a> The host holds the session page of
the terminal's project and, beside it, a leased viewed page for each other listed
project (one the project switcher offers) that a session-API caller or a paired device
names. A request that names such a project, or a session on its page, loads the page in
the turn that serves it and renews its lease. A viewed page is dropped once its lease is
idle, when more than a fixed number are held, when its project leaves the list, or when
the last paired device disconnects; a terminal switch promotes the target's viewed page
and keeps the previous page loaded while its lease is live. Lookups by session id reach
every loaded page, while the terminal's list, selection, and automation that applies the
active project's settings stay on the active page. Sessions that a viewed project's
callers create, and syncs they request, start from that project's own checkout and
stored defaults, join its page rather than the terminal's list, and report in that
project's status.

<a id="architecture-runtime-flow-git-status"></a> The sync orchestrator polls git status
for exactly the loaded pages. It reads the active project in its own loop and starts a
pass for each viewed project in a task of its own, at most one per project at a time, so
a slow or failing project never delays the active one. Every project keeps its own fetch
backoff, and two fetches or a fetch and a sync of one project never overlap. Each polled
project has its own versioned context, and a result applies only to the project and page
that its context still describes, so a result from before a reload, after a drop, or
from the project's role before a terminal switch is discarded. The review-request
refresh still covers the active project only: a viewed page's linked review requests
wait for their project to become active, or for its sync. Beside each scheduled
review-request pass, the orchestrator also polls the open node pull requests of the
active page's sessions in a capped number of forge reads per pass and sends each reading
as `AppEvent::NodePullRequestPolled`; the reducer stores the readings of the current
context's generation and follows up a merge, a close, failed checks, or a conflict as
[Polling](@/docs/core-components/durable-components/node-pull-request.md#polling),
[Checks Follow-up](@/docs/core-components/durable-components/node-pull-request.md#checks-follow-up),
and
[Freeing a Merged Worktree](@/docs/core-components/durable-components/node-pull-request.md#freeing-a-merged-worktree)
describe. A recorded merge starts a reconcile of the session and a publishing run of it,
whose restacks move the branches built on the merged one.

<a id="architecture-runtime-flow-remote-control"></a> The
[remote-control](@/docs/usage/remote-control.md) server, which serves devices over the
relay link, runs on the foreground runtime's Tokio executor but owns no application
state. It calls the session API through the mailbox like any programmatic caller, under
the remote initiator: the foreground turn that serves each of its requests answers a
project the host does not list, or a session that no listed project's page holds, as
missing, and refuses any operation remote control does not serve. A device's request
loads and leases the page of the listed project it names, or of a listed session's
project, as a session-API caller's does.

While a device is connected, the session-change revision follows a fingerprint of what
the session API reports from memory. Each foreground cycle, and each step of a
foreground request that drives the mailbox itself, compares it once and advances the
revision when it differs, however the change was made; the fingerprint reads no clock
and no database, so it stays unchanged while nothing a device reads changes. Explicit
publishes remain only for state the database alone holds: session updates, which carry
transcripts, reloads, mailbox mutations, and admitted graph mutations. Connected clients
then fetch the list and the open session again, so remote views converge on durable
state instead of replaying events. A session diff query and a session file listing
capture their source in the mailbox and answer the caller directly from a detached or
blocking task, so they add no reducer event.

## App Event Reducer

<a id="architecture-runtime-flow-app-events"></a> `App::apply_app_events()` is the
single application path for background state changes. It batches updates and orders
effects around snapshot mutation; expensive reloads and Git reads stay off the input
path.

Results carry session, operation, or request generations, so the reducer rejects stale
completions after navigation, cancellation, or replacement. Review claims and the
changed-diff identity persist together, so restart can resume a pending review without
reviewing an unchanged diff again. A rebase without conflicts keeps the review, and so
does a read-only orchestrator turn as it starts and as it completes; a conflict
invalidates it before assistance edits files, and so does a graph node that changes the
session's worktree.

Terminal session states release workers. Forge updates may mark a session `Merged`, but
only a successful manual target sync archives it as `Done`.

## Session Chat Rendering

<a id="architecture-runtime-flow-session-chat"></a> Durable transcript rows hold user
prompts, final answers, and workflow notices. Typed transient slots hold progress,
queued actions, the running turn's live timeline, and review output. Chat messages and
workflow actions share one submission sequence for display and execution; generated
prompts enter durable history only when the worker starts them, so canceled waiting work
is never replayed.

Rendering reads snapshots and performs no workflow side effects. Runtime-owned caches
share derived layout between scrolling and painting and invalidate on content, width, or
theme changes.

A running turn's streamed output and tool activity share one live-timeline mailbox that
the worker reduces in arrival order and the foreground groups once per frame while it
changes. The saved answer or failure notice replaces it, and the foreground keeps one
timeline slot per run, so turns that overlap in one session never replace or clear each
other's timeline. The live timeline is never persisted or replayed. Post-turn processing
saves a turn summary, without a model call, before the answer or failure notice; turn
summaries are saved history but excluded from provider replay. Harness sessions stream
model output and tool rows on the same path, in order with the narration around them,
and a fast stream cannot flood the event loop. When a harness turn compacts the
session's earlier context, or fails to, the worker saves a `TurnEvent::Notice` as a
workflow notice ahead of the turn's answer, which provider replay leaves out.

Token usage travels the same worker event path as the shared `TurnUsage` contract, and
details a backend does not report stay unknown rather than zero. A running turn reports
cumulative usage that the final `TurnResult.usage` supersedes, keyed by the turn so
concurrent attempts stay separate; post-turn handling persists the final usage per model
and records the latest context fill on the session. A native harness turn that failed
returns no result, so it sends its report as `TurnEvent::HarnessReport`, which is stored
as a completed turn's report is; a turn stopped while it ran stores none. An agent whose
usage totals run across a resumed session also returns an opaque checkpoint with the
folder it ran in. Chat turns, task turns, and utility runs share the session's worktree,
whose most recent conversation the next resumed turn continues, so the session keeps one
checkpoint: every session turn replaces it, and a utility run replaces it only when it
ran in that same folder. Utility runs record their usage through the Run Worker under
the session and purpose their `RunScope` names. No model call is added: usage is a
consequence of the turns that run.

Sandbox notices travel the same path as `TurnEvent::Notice`. Session turns, sync
assistance turns, and execution-graph and task turns relay the turn's events before the
consumer and append each sandbox notice as a workflow notice as soon as it arrives;
provider replay leaves them out. The `agentty` binary dispatches the native sandbox
helper before it starts any runtime, so a harness can start the same executable as its
helper.

Commands the user approves to run outside the sandbox take the question path instead of
a turn event. A harness session turn returns each refused request as a question; the
answer reducer stores approving answers in `ag-store` before it queues the reply turn,
and any other answer to such a question removes that command's approval, so the latest
answer decides. Session turn preparation reads the approvals into
`TurnRequest::sandbox_escapes`, using up the ones granted for one turn.

Unless the turn is read-only, the same relay refreshes the session's diff stats when a
tool call that may edit files finishes, at most once per throttle interval. A refresh
still pending when the turn's events end runs before post-turn effects start.

Session chat also routes replies for
[execution graphs](@/docs/architecture/execution-graphs.md). A pending graph proposal, a
graph node waiting for answers, and an output a pending node waits to see accepted each
wait for a chat reply, across all of the session's graphs, and are answered one at a
time in the order they arose; see
[reply order](@/docs/core-components/execution-components/graph-proposals.md#reply-order).
The message is a reply to that exact proposal version, execution, or output version. A
reply to an output of the session's newest working graph first resumes that graph
through the command gateway when it is paused, so the work stays inside it. A read-only
utility run on the Run Worker classifies replies that need a decision, and the resulting
action enters the shared command gateway. Proposal and output replies are saved with
their first decision, so recovery after a restart or project switch decides or applies a
reply whose action was not attempted. Pending graph questions open the ordinary question
panel bound to the exact asking version or execution, so a reply never reaches work that
asked later. The session API reports the same questions in a session snapshot while the
turn asks none, with an opaque key of the work that asks them; a complete answer set
names that key and is refused once other work is pending, so answers never reach work
they were not entered for.

## Session Turn Data Flow

<a id="architecture-runtime-flow-turn"></a> `ag-session::SessionService` provides the
frontend-neutral lifecycle API. Agentty's bounded session-runtime mailbox executes its
requests against the foreground session manager without sharing `App` behind a mutex.
The [Command Gateway](@/docs/core-components/control-plane/command-gateway.md) admits
terminal and programmatic mutations; accepted workflows persist
[messages](@/docs/core-components/durable-components/message.md) and operations before
workers execute them. [Tasks](@/docs/core-components/durable-components/task.md) and
execution graphs use the same gateway and serial session worker, except that read-only
graph task conversations, and those in a task worktree of their own, run beside it,
ordered only by their Env lease. As the worker starts a chat turn, it decides whether
the turn is the session's read-only orchestrator turn, an automatic turn or a message
the user wrote while the session's orchestrator is on, and records the operation's kind
as `orchestrator_turn` when it is. Such a turn holds the session worktree's lease as a
shared reader, beside graph readers, and runs read-only with branch effects withheld;
all other session work holds the lease alone.

```mermaid
flowchart TD
  UI[Terminal input] --> API[Session service]
  Coordinator --> API
  API --> Mailbox[Foreground mailbox]
  Mailbox --> Worker[Session worker]
  Worker --> Runtime[Agent runtime]
  Runtime --> Harness
  Harness --> LLM
  Worker --> Store[Persist final result]
  Store --> Reducer[Project UI state]
```

1. Runtime converts composer state into a typed application request.
1. The application persists an operation before sending it to the session worker.
1. The worker checks cancellation, preparation, and isolation, then executes in shared
   submission order.
1. Turn preparation resolves current settings and submits a `TurnRequest` through
   `SessionRunClient` after acquiring shared session capacity.
1. Progress remains transient. Post-turn handling persists the answer, questions, usage,
   and provider continuation state before projecting them into the UI.
1. Ordered post-processing commits changes, coordinates publishing, refreshes diff
   metadata, and enters `Review` or `Question`.

The worker applies each harness's configured
[execution policy](@/docs/core-components/execution-components/run-worker.md#execution-policy)
before dispatch. Model changes pause scheduling, wait for active work, and save the
selection and conversation reset atomically before a new channel is composed.

### Operation Lifecycle and Recovery

<a id="architecture-session-operation-lifecycle"></a> Operations move from `queued` to
`running`, then `done`, `failed`, or `canceled`. Stable coordinator operation IDs
prevent duplicate delivery, and persisted cancellation takes precedence at settlement.

Startup reconciles unfinished operations before admitting sessions: interrupted rebases
are cleaned up, affected sessions return to `Review`, and abandoned operations fail with
an interruption reason. Storage or Git failures stop startup for retry. Previously
executed mutating requests are never replayed.

`SessionRunClient` names each session turn an operation submits with the operation's ID
and the turn's position in it. A failed or canceled operation with a stable ID can be
claimed again, and then submits its turns under the same names. A native Harness session
answers a name with the recorded answer, without another model request, while the turn
it recorded under it is still the session's newest; a turn that failed, was interrupted,
or changed, and any turn the session has moved on from, runs again. A turn changes when
the host restarts from a shell that exports one more or one fewer variable, since the
recorded request names every variable its commands receive, or when it is sent again
without the full session contract once Agentty stored that turn's conversation marker.
Agentty adds a recorded answer to its transcript unless the transcript already ends with
it. Other backends ignore the name.

### Status Transition Rules

<a id="architecture-runtime-flow-status"></a> `Status::can_transition_to()` and workflow
eligibility policies govern lifecycle changes. See
[Session Lifecycle](@/docs/usage/workflow.md#session-lifecycle) for visible states.
Graph proposal generation and reply decisions hold a `Draft` or `Review` session
`InProgress` through a lease backed by a running operation. The foreground claims the
lease in memory before spawning the task, which then persists the operation and status;
the last lease or turn to finish returns the session to `Review`, and an older status
write never overwrites a newer one.

## Agent Channel Architecture

<a id="architecture-agent-channel"></a> External adapters implement transport-neutral
contracts. Composition selects the adapter; workers own its execution and cleanup.

<a id="architecture-key-types"></a> Types from `ag-contracts`:

| Type               | Purpose                                     |
| ------------------ | ------------------------------------------- |
| `TurnRequest`      | Inputs, permissions, settings, agent        |
| `TurnContinuation` | Fresh, replay, or native-resume context     |
| `TurnEvent`        | Progress, usage, failure, PID updates       |
| `TurnResult`       | Answer, usage, provider identity            |
| `TurnUsage`        | Per-model tokens, estimated cost, context   |
| `AgentRequestKind` | Start, resume, account-read, utility intent |

<a id="architecture-provider-conversation-id-flow"></a> Successful turns persist the
provider conversation identity and the applied instruction fingerprint. Matching
continuations can send compact reminders; changed policy or lost context requires a full
bootstrap or transcript replay. A session's first turn replays nothing, because its
transcript holds only that turn's prompt and notices. Replay does not require
provider-native resume: each graph attempt starts a fresh provider conversation with
only its node's history. Codex and Antigravity keep resident runtimes between turns;
runtime cleanup owns their subprocesses and descendants.

<a id="architecture-session-isolation-guards"></a> Every turn validates its worktree and
expected branch. Main-checkout status is compared before and after work, warning on new
tracked changes. Base mutations require a clean target. Permissions travel with each
request, and runtime identity includes the permission mode so writable processes are
never reused for read-only work. Provider-specific limits are described in
[Agents & Models](@/docs/agents/backends.md).

## Agent Interaction Protocol Flow

<a id="architecture-agent-interaction-protocol"></a> `ag-protocol` defines shared
response schemas, parsing, diagnostics, prompt envelopes, and repair requests. Session
turns return a structured response; utilities, reviews, and graph proposals use narrower
request-specific schemas. The transport schema offers each optional field only to the
`SessionTurnKind` that uses it, and the parser still accepts and defaults every field.
The host picks the kind from the turn's setup, never from its content, so every turn of
one kind sends the same schema bytes and keeps the prompt cache. Switching kind within
one conversation costs the cached prefix and, on Antigravity, a runtime restart, so the
review kind follows the session's review request rather than each turn's threads.

`graph_directives` are actions on the session's execution graphs that only a turn
orchestrating them may request. Such a turn carries an orchestrator brief, which every
channel prepends as fenced untrusted data; `SessionRunClient` clears the directives of
every turn without one, and hosts read directives only from a briefed turn's live
result, never from a stored response. A malformed directive never fails the parse or
makes the parser ask for a repair: it becomes one invalid item. The session worker sets
a brief on user chat turns of
[orchestrated sessions](@/docs/core-components/execution-components/orchestrator.md).

Policy is delivered separately from user input and evidence. Workspace paths, history,
malformed output, and diagnostics are encoded as data, so quoted instructions cannot
override policy. Adapters prefer native schema enforcement and fail closed when output
cannot be validated; bounded repair attempts keep the request's schema and permissions.
Provider transport and parsing differences stay inside `ag-agent`.

## Clarification Question Loop

<a id="architecture-agent-question-loop"></a> Questions persist before the session
enters `Question`. Runtime collects answers and submits one continuation through the
worker. Ending question mode without answering restores `Review` and wakes queued branch
work; it does not submit an empty reply.

## Background Task Catalog

<a id="architecture-runtime-flow-background-tasks"></a>

| Work                                | Trigger                                               |
| ----------------------------------- | ----------------------------------------------------- |
| Project status and forge refresh    | Startup, project switch, periodic refresh             |
| Agentty update                      | Startup and periodically, failures back off           |
| Agent CLI discovery and update      | Startup                                               |
| Harness model listing               | Session picker or `ag-harness` `/model`               |
| `ChatGPT` plan sign-in              | Composer sign-in popup                                |
| Project discovery                   | Accepted discovery suggestion                         |
| Worktree preparation and cleanup    | Session lifecycle                                     |
| Archived worktree sweep             | Startup                                               |
| File indexing and image capture     | Composer interaction                                  |
| Full diff and Markdown preview      | Inspection request; refreshed while open              |
| Session size and line totals        | Finished tool calls, throttled                        |
| Process resource sampling           | Foreground ticks, rate-limited                        |
| Title and commit-message generation | Session input and changed turns                       |
| Focused review                      | Eligible changed diff or manual request               |
| Publish, sync, merge                | User request or ordered workflow                      |
| Platform Sync task requests         | First message, turns, session end                     |
| Node worktree publishing check      | Pass settling a graph with a standalone node; startup |

<a id="architecture-runtime-flow-platform-sync"></a> While the account answer enables a
platform's Sync and the session's project names a Sync project, a session's first
message records a `checking` row and sends its start request in the background, beside
workspace preparation. Every start of a first turn holds its prompt until that request
resolves: a held task or a failure starts the session, and a conflict waits for the
user. Each request runs in the background and reports through
`AppEvent::PlatformTaskUpdated`, none repeats after a failure, and none delays or fails
the user's action. Startup marks unanswered starts `interrupted` instead of repeating
them. The row also keeps the milestone and context of the task the session took, which
every session, task-agent, and task-conversation graph-node turn carries fenced as
reference data. Those turns, except automatic orchestrator turns, also reach the
platform's Sync tools through a loopback MCP proxy that the session's worker starts and
keeps between turns; see
[Agentty Platform](@/docs/usage/platform.md#usage-platform-sync-tools).

The node worktree publishing check runs once per session at a time; a request while it
runs makes it go once more. A read it needs that fails is a wait saying so, never an
earlier status. A worktree whose Env gate a host step holds waits, and a separate task
checks the session again once the step lets go. It keeps what it found in memory and
pushes each worktree that may be published in the hold of its gate that read it. A
worktree whose commit messages are not in their cleaned form is first
[reworded](@/docs/core-components/durable-components/node-pull-request.md#rewording)
under the gate for writing, and read once more.

After a check of a session that may publish, the same run links each chain of open node
pull requests that gained a member into a GitHub stack, as
[Pull Request Stacks](@/docs/core-components/durable-components/node-pull-request.md#pull-request-stacks)
describes; a link the forge does not make leaves the bases as they were opened. It then
restacks its node branches, as
[Restacking](@/docs/core-components/durable-components/node-pull-request.md#restacking)
plans them. Each restack holds the worktree's Env gate for writing, stores the restack
before it rebases, and a finished rebase makes the run go once more, which pushes the
branch under the lease of the commit pushed before, so its pull request stays. A rebase
that stops for conflicts is aborted and, while the pull request is open and fewer fixers
than its cap ran for it, handed to a fixer node, which resolves the conflicts in the
worktree while the restack stays stored; each later run settles it as the fixer finishes
or fails. Otherwise the base is put back and the onto commit goes into the pull
request's follow-up ledger, so the same move is not tried again. A branch that left a
merged base then has its open pull request moved to the branch it was rebased onto, once
per base commit, and its stack linked again. Startup ends a restack a crash left before
it reconciles the worktrees; a stuck one stays stored, which keeps its worktree, and
says so once.

All model-backed tasks use `RunClient` or `SessionRunClient`. Commit hooks, which need
no model, run through `SessionCommandClient` inside the native sandbox, writing a
throwaway index and object directory in the command's temporary directory rather than
Git metadata, and host Git then commits with hooks disabled. The trajectory page reads a
harness session's settled turns, also without a model, through `SessionTranscriptClient`
in a background task, and ignores a read for a page that closed or reopened meanwhile.
Subprocesses have bounded execution and cleanup, and background results keep their
original session and project identity.

An automatic focused review keeps its durable trigger while a live driver dispatches a
graph that does the session's work and can still finish. It starts once that graph
completes, fails, exhausts a budget, or its driver stops. A node turn that has ended
while its driver still settles the response counts as running, not failed.

Focused review checks captured diff fragments, cross-file risks, and consolidation as a
[static execution graph](@/docs/architecture/execution-graphs.md#focused-review-graph).
It cites evidence against the captured diff rather than a newer worktree, reports
coverage limits explicitly, and checkpoints successful calls so retries reuse them.
Commit-message generation summarizes large diffs and falls back to bounded context; it
never discards worktree changes to fit a prompt.

## Sync, Merge, and Rebase Flows

<a id="architecture-runtime-flow-git-workflows"></a> Git and forge effects stay behind
`GitClient` and `ReviewRequestClient`:

- **Project sync** runs each project independently, coalesces duplicate requests for one
  project, pauses that project's background fetch, and blocks its conflicting base
  mutations without blocking navigation, other projects, or isolated session turns. A
  queued or running merge in any project blocks every project's sync.
- **Local merge** rebases and squash-merges an unlinked session, preserving its commit
  message.
- **Session sync** rebases onto the local or remote base. Agent assistance resolves
  conflicts; Agentty owns staging, hook checks, continuation, and bounded repair.
- **Publishing** shares branch ownership with sync and auto-push. A forced push names
  the exact remote value it expects, never a bare `--force-with-lease`; project sync
  pushes the base branch without force; a review-request description is regenerated by a
  read-only utility run and keeps existing content.
- **Pull-request merge** holds the session in `Queued`, so no turn or sync starts, and
  holds its branch-operation lock while `ReviewRequestClient` rechecks readiness and
  merges, queues, or refuses a linked GitHub pull request. The reducer then applies its
  refresh exactly as a review-request refresh, so a merged request marks `Merged`, a
  queued one stays `Queued`, and any other outcome returns to `Review` or `Watching`.
- **Remote merge** marks `Merged`. A successful manual target sync persists archival
  before cleanup. A review request closed without merging cancels the session with the
  same cleanup as an in-app cancel.
- **Review-request refresh** polls each target periodically, and a target whose result
  keeps repeating drops to an idle cadence until it changes, so external changes arrive
  late by a bounded delay. Explicit refreshes and manual sync poll every target; watched
  requests with running checks keep the full cadence.
- **Review-request watching** is opt-in per session. For sessions in `Watching`, forge
  refresh reports head commit, conflicts, checks, and unresolved threads from trusted
  bots configured in `.agentty/review-watch.json`. The reducer starts at most one
  follow-up per report through the ordinary sync, review-comment, or reply workflow and
  persists it so unchanged forge state does not repeat it.

Review-comment targets persist before execution and stay scoped to the linked open
review request. Outcomes bind to the fix commit; durable posting markers allow retries
without duplicate replies. Only `fixed` threads resolve; `no_change_needed` receives a
reply and stays open. Cancellation drops in-flight Git and forge work but does not undo
effects already accepted remotely.

## Persistence and Recovery Boundaries

<a id="architecture-runtime-flow-persistence"></a> SQLite is authoritative for restart
recovery; live handles and immutable snapshots serve rendering. Operation admission,
turn completion, review evidence, and cleanup intent persist before their dependent side
effects. Recoverable failures stay visible instead of claiming success. Startup fails
abandoned queued operations without dismissing pending clarification.

<a id="architecture-runtime-flow-pending-input"></a> Unsent input also reaches SQLite.
Every change to a session's chat queue writes the whole queue under a per-session lock,
so the last write carries the latest queue. A failed write is retried once, then
reported in the session transcript, and a worker that closes leaves the stored queue
alone. Loading a session's handles for the first time puts the stored prompts back in
its queue, held: the scheduler treats a held front prompt as no message, so other work
runs and the prompts wait. The next chat message in a status that allows review actions
releases them ahead of itself, and a review-comment reply releases them before it joins
the queue behind them. When the stored prompts cannot be read, the queue starts empty
and its writes skip the store so the stored rows survive. The foreground hands changed
composers and saved composers to a background writer that graceful shutdown waits for,
and startup restores stored drafts as saved composers.

Each Harness session keeps its durable history under `harness/<session id>/` in the
Agentty root, outside the worktree; deleting, canceling, or rolling back the session
removes it. See [Agentty Harness Design](@/docs/architecture/ag-harness-design.md).

<a id="architecture-runtime-flow-worktree-cleanup"></a> Archiving a session as `Done` or
`Canceled` removes its worktree in the background, after the status is saved; the in-app
merge instead removes it before saving `Done` and returns to `Review` on failure.
Cleanup deletes the directory first, then prunes Git's record of the worktree and
deletes the session branch, attempting every step and reporting failures once. One lane
serializes archived-session and deletion cleanups, so large removals never run
concurrently. Startup captures the archived sessions before handling any event and
sweeps their leftover folders in the background under that lane, rechecking each row; it
skips any folder that a non-archived session also maps to, symbolic links, and
directories without a session row.

## Headless execution ownership

`ag-worker` owns ordering, execution, heartbeats, cancellation, and operation
settlement. Hosts supply question policy and ordered Git and forge effects. Closing a
mailbox settles or cancels outstanding work and notifies every caller. Operation
completion includes post-processing, not only model completion.

Chat turns always run with editing permissions. Turn preparation resolves reasoning
level, response style, speed, and agent after workspace preparation; the model selection
travels with the queued turn. Agent application state is saved only after a successful
turn.

<a id="architecture-runtime-flow-steering"></a> Steering bypasses the queue without
breaking ordering: the foreground removes the leading steerable chat prompts so the
worker cannot also start them, and a background task offers each to the running session
turn through the worker's own `SessionRunClient::steer`. Deliveries for one session run
one at a time, and a delivery that finds an older prompt back in the queue follows it
instead of overtaking it. Accepted prompts become durable user prompts; the first
rejection returns it and every later prompt to their queue positions and wakes the
worker. If the user stopped that turn, they are discarded with the rest of the queue
instead. After each turn the worker waits for the session's deliveries before it selects
more work, so a prompt joins only the turn it was taken for, and a returned prompt runs
before newer queued ones. The worker marks a session steerable only while it runs a chat
turn, so agent-task and graph turns, which use their own conversations, leave queued
chat waiting. Only adapters reporting `supports_turn_steering` accept steering, and only
for session turns. Each adapter's delivery, its handling of the results that follow, and
a Codex turn that waits for pending `turn/steer` answers are documented in the Claude
CLI and Codex app-server modules of `ag-agent`.

The `GraphExecutor` runs dependency-ready graph nodes on the session and utility paths
and on lanes beside the serial session worker; see
[Graph Executor](@/docs/core-components/execution-components/graph-executor.md).

## Utility run supervision

Utility runs carry purpose, session or project ownership, and inherited cancellation.
Nested utilities run directly under worker supervision instead of queueing behind the
session command that awaits them. Session deletion waits for utilities before removing
resources. Application shutdown gives workers, setup, cleanup, and telemetry flushing
one shared grace period; unfinished records remain for startup recovery. A restart into
an installed update first stops new work and the update task, then runs the same
shutdown, closes the database, restores the terminal, and releases the instance lock;
the process is replaced only after the async runtime is gone, so dropping any run the
deadline abandoned has killed its process groups. See
[Run Worker](@/docs/core-components/execution-components/run-worker.md).

A restart requested while work runs waits instead. It closes a reversible work hold in
`AppServices`: session workers stop taking queued messages, new session commands,
agent-task claims, and steering are refused, command admission queues follow-ups to
running or review-ready sessions instead of starting turns and refuses other replies,
and graph drivers start no new dispatch pass, while a running pass admits no more nodes
through the executor's admission hold. Automatic orchestrator turns are not claimed and
automatic focused reviews stay deferred. Commands already admitted keep running. A
message queued under the hold goes through the same queue store as any other, and a
refused first prompt stays in its composer, so the cleanup wait before the restart
writes both, and the new version restores them as a held queue and a saved draft. The
runtime loop re-checks readiness periodically; once no work runs, it probes the
installed binary's version again and then takes the idle restart path above. Canceling
releases the hold, wakes the session workers and graph drivers, and emits an update for
every loaded session and every deferred automatic review so deferred automatic turns and
reviews start.

## Execution Traces

The application owns optional OTLP export. Turn and utility spans keep their initiating
trace context across queues and background tasks, and the turn span includes ordered
post-processing and settlement. Workflows spawned outside the worker queue start a root
before spawning and carry it into the task, linked to their initiating operation, and
their phases and utilities nest beneath it, as they do beneath queued `session.sync` and
`session.publish` roots. `ag-git` and `ag-forge` record each Git and forge CLI
subprocess at their command boundaries only beneath an active trace, so untraced
background polling starts no traces. Provider adapters export only allowlisted
categories and numeric metadata; prompt and reasoning content never enter traces, and
tool content is captured only when the host opts in. Incomplete provider events are
labeled rather than inferred. The exporter shuts down after worker cleanup and terminal
restoration. Its export failure subscription reaches the terminal UI through a task that
forwards each first failure of a signal and reason as an `AppEvent` for the status bar,
and ends when the subscription ends after shutdown; a headless run writes them to
standard error instead. See [Session Traces](@/docs/usage/telemetry.md#session-traces)
and [Local Usage Events](@/docs/usage/telemetry.md#local-usage-events).

Host work outside turns has its own independent roots: startup, each sync orchestrator
pass and each viewed project's pass, manual project sync, and foreground cycles slow
enough to matter. A failed phase fails its pass while the best-effort snapshot is still
emitted, and a superseded pass ends canceled. Their phases and attributes are documented
where they are recorded, in `main.rs`, `app/sync.rs`, `app/node_pull_request_sync.rs`,
and `runtime/latency.rs`.
