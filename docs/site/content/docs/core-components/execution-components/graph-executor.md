+++
title = "Graph Executor"
description = "How a ready execution graph node is claimed, placed in its Env, run on a worker lane, and settled."
weight = 4
+++

The graph executor takes ready nodes of an
[execution graph](@/docs/core-components/durable-components/execution-graph.md) from the
saved snapshot to a model turn and stores what each returns. `ag-worker` owns
`GraphExecutor`; Agentty supplies its storage adapter, Env resolver, and node runners,
and a graph driver that calls it. It lets independent nodes run concurrently while the
store admits each node exactly once.

## Connections

```mermaid
flowchart TD
  D[Graph Driver] -->|run_ready_pass| X[Graph Executor]
  X -->|slots, leases| GR[Graph Resources]
  X -->|locate, prepare| E[Env Resolver]
  X -.->|claim, finish, fail| S[(Graph records)]
  X -->|GraphRunRequest| N[Node runner]
  N -->|session writer| SW[Serial session worker]
  N -->|reader, task worktree| B[Lane beside the worker]
  N -->|fresh node| U[Utility worker]
```

## One Node's Path

A scan walks the graph's current revision in declaration order. For each node:

1. **Slot:** take one of the shared graph dispatch slots and, for a fresh node, its
   [Env lease](@/docs/core-components/execution-components/graph-resources.md#workspace-access).
1. **Budget:** reserve the node's first provider call.
1. **Locate:** `GraphEnvResolver::locate` names where the node would run, with no
   durable effect.
1. **Claim:** `GraphDispatchRepository::claim`, or `claim_gated` for a writer, checks
   and creates the execution in one transaction; see
   [guarantees](@/docs/core-components/durable-components/execution-graph.md#guarantees).
   A writer's claim also asks the disk and writer gates.
1. **Prepare:** `GraphEnvResolver::prepare` readies the location at most once per claim,
   such as creating a
   [task worktree](@/docs/core-components/durable-components/task-worktree.md).
1. **Run:** the node runner executes it on its lane, with the host permission ceiling
   intersected with its definition's permissions.
1. **Settle:** after the node's effects, `finish` saves the complete schema-valid
   response and validates a question-free one; `fail` records a runner, preparation,
   effect, or panic failure, which publishes no validated output.

A refused step leaves the node unclaimed and returns what it took, as
[Graph Resources](@/docs/core-components/execution-components/graph-resources.md)
describes; an admitted node holds its leases through settlement. A running call scans
again when one of its nodes settles, a resource it waited for frees, or the host calls
`rescan`, and reloads the graph each time. With `with_wave_limit`, each wave settles
first.

## Node Commits

A writer's turn ends through the session's post-turn effects, whose commit steps belong
to the node, not to the session chat, in the session worktree and in a task worktree
alike:

| Where             | What it shows                                                                           |
| ----------------- | --------------------------------------------------------------------------------------- |
| Graph row         | The step: `committing`, or `fixing a commit failure, attempt N/M`                       |
| Node details      | The step and each failed attempt with its first error line                              |
| Session status    | Nothing: no `Committing...` label, and no attempt headers in the transcript             |
| Chat, on success  | One transient `[Commit]` notice that names the node (and its branch in a task worktree) |
| Chat, no changes  | The same notice; the transcript keeps no `[Commit]` notice                              |
| Chat, on failure  | One `[Commit Error]` notice that names the node, the hook, and its first error          |
| Orchestrator, too | The node's settled event, whose failure carries the same words                          |

The failure line names the failed `pre-commit` hook and the first line of its output,
cleaned like any other excerpt: hidden characters are removed, credentials are redacted,
and it is shortened. A commit that fails for another reason reports its own first line.
The node's attempts are not written to any transcript.

A hook that cannot run at all, because a tool it starts is missing from the commit
environment, is reported as an environment problem on the first attempt: commit
assistance edits files, which cannot install the tool, so it spends no attempt.

### Retrying Only the Commit

A node whose turn succeeded and whose follow-up steps then failed keeps its saved
response. The node waits as `Uncommitted`, which says its work is done and uncommitted,
instead of `Failed`:

- Its graph stays `Blocked` or `Paused`, so it stays resumable, instead of failing.
- Its dependents wait, as they do for a failed prerequisite.
- A retry (`t` in the inspector, or `Retry` in the session API) runs only those steps on
  the saved response: no turn, no provider call for it, and no second charge of its
  usage. The attempt commits on top of the work in the node's worktree and settles the
  node with the saved response.
- A retry that fails again leaves the node `Uncommitted`, so it can be retried again.
  Revision guidance on the node still runs its turn again.
- The turn's notes were not saved with its response, so a retry that only commits adds
  none to the session notes.
- The orchestrator has no retry directive, so it cannot ask for this retry.

The state is derived, not stored: a node is uncommitted while its latest execution
failed after its turn was saved, which covers an interrupted application too. See the
[execution graph](@/docs/core-components/durable-components/execution-graph.md#node-states).

## Contexts and Lanes

`GraphContext::TaskConversation` gives each node its own task, whose attempts keep an
isolated history; `GraphContext::Fresh` starts an independent utility run per execution.

| Node                                 | Runs on                                             |
| ------------------------------------ | --------------------------------------------------- |
| Task writer in the session worktree  | The serial session worker, in order with chat turns |
| Read-only task conversation          | Beside the serial worker, overlapping other readers |
| Task conversation in a task worktree | Beside the serial worker, apart from session work   |
| Fresh utility                        | The utility worker, through `GraphUtilityRunner`    |

Agentty admits fresh nodes of explicitly launched graphs only as `SharedRead`, so their
writers are task conversations. A node beside the worker leaves session status to its
graph lease, so it neither waits for nor hides a pending chat question; stopping the
session cancels it.

## Focused Review

Each focused-review generation launches its own graph of `BackgroundRead` fresh nodes,
one per diff fragment, joined by a cross-file node and a consolidation node. It runs
with `with_wave_limit`, and each node coordinates its child utility calls through
`RunWorker::coordinate_recorded`, holding no utility slot while they run. See
[Focused Review Graph](@/docs/architecture/execution-graphs.md#focused-review-graph).

## Graph Driver

Agentty's `GraphDriver` follows one graph from an explicit launch, approval, or resume
until the graph completes or is canceled. It keeps the executor and live budgets when
dispatch stops; what starts a stopped one again is in the
[guarantees](@/docs/core-components/durable-components/execution-graph.md#guarantees).

- While its session is in a state that cannot dispatch, it parks and leaves the writer
  queue until woken.
- During a pass, which lasts as long as its longest turn, it forwards each gate change,
  such as a freed worktree or an accepted output, and each disk-wait tick as a rescan.
- When a node settles, beside the running pass, it reconciles and measures the session's
  task worktrees, announces an output awaiting approval, and records orchestration
  events.
- After a pass it finishes the pass's session status leases. A failed pass stops the
  driver unless some node of the graph has executed.

## Session Status and Settlement

Each running node, each task worktree being prepared, and each proposal generation and
reply decision holds a `GraphActivity` lease that shows the session `InProgress`. A
node's lease lasts until the driver settles the pass that ran it, including between a
node and the dependent it unblocks. The lease's recovery operation never blocks graph
claims.

A run turns terminal before settlement stores its response, so hosts sample
`GraphExecutor::unsettled_executions` before reading progress and report those nodes as
running. A finished run without a response that no live executor owns, such as after a
restart or a failed store, stays failed until an explicit retry.

See [Run Worker](@/docs/core-components/execution-components/run-worker.md) for budgets,
[Graph Node API](@/docs/core-components/execution-components/graph-node-api.md) for what
a node receives and returns, and
[Execution Graphs](@/docs/architecture/execution-graphs.md#static-dispatch) for the
design reasons.
[Graph Machinery](@/docs/core-components/component-map.md#graph-machinery) shows how the
graph components fit together.
