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
flowchart LR
  D[Graph Driver] -->|run_ready_pass| X[Graph Executor]
  X -->|slots and Env leases| GR[Graph Resources]
  X -->|locate, prepare| E[Env Resolver]
  X -.->|atomic claim, finish, fail| S[(Execution Graph records)]
  X -->|GraphRunRequest| N[Node runner]
  N -->|writer in the session worktree| SW[Serial session worker]
  N -->|reader or task-worktree node| B[Lane beside the worker]
  N -->|fresh node| U[Utility worker]
  SW --> R[Agent Runtime]
  B --> R
  U --> R
```

## One Node's Path

A scan walks the graph's current revision in declaration order. For each node:

1. **Slot:** take one of the shared graph dispatch slots. A fresh node also takes its
   in-memory Env lease here; a task-conversation runner takes it once the session worker
   selects the command, so earlier session commands never wait behind it.
1. **Budget:** reserve the node's first provider call.
1. **Locate:** `GraphEnvResolver::locate` names where the node would run, with no
   durable effect.
1. **Claim:** `GraphDispatchRepository::claim_gated` checks and creates the execution in
   one transaction; see
   [guarantees](@/docs/core-components/durable-components/execution-graph.md#guarantees).
   A writer's claim also asks the disk and writer gates.
1. **Prepare:** `GraphEnvResolver::prepare` readies the location at most once per claim,
   such as creating a [task worktree](@/docs/core-components/durable-components/env.md).
1. **Run:** the node runner executes it on its lane, with the host permission ceiling
   intersected with its definition's permissions.
1. **Settle:** after the node's effects, `finish` saves the complete schema-valid
   response and validates a question-free one; `fail` records a runner, preparation,
   effect, or panic failure, which publishes no validated output.

A refused step leaves the node unclaimed and returns what it took, as
[Graph Resources](@/docs/core-components/execution-components/graph-resources.md)
describes; an admitted node holds its leases through settlement.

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
writers are task conversations; focused review's fresh nodes are `BackgroundRead`. A
node beside the worker leaves session status to its graph lease, so it neither waits for
nor hides a pending chat question; stopping the session cancels it. A fresh node may
coordinate child utility calls through `RunWorker::coordinate_recorded`, as the focused
review's do: it holds no utility slot while they run and settles after their cleanup.

## Scans

- A running call scans again when one of its nodes settles, when a slot, writer slot, or
  Env it waited for frees, or when the host calls `GraphExecutor::rescan`. A node that
  becomes ready starts while its peers still run.
- Each scan reloads the graph, so nodes an expansion appended dispatch in the same call.
  With `with_wave_limit`, as focused review uses, each wave settles before the next.
- The call returns once a scan admitted nothing and nothing it admitted still runs. A
  failure or canceled run scope starts nothing more and returns after every admitted
  node settled; `run_ready_pass` keeps the receipts of the nodes it admitted.

## Graph Driver

Agentty's `GraphDriver` follows one graph from an explicit launch, approval, or resume
until the graph completes or is canceled. It keeps the executor and live budgets when
dispatch stops. Only an explicit resume, an approved expansion, or a saved chat reply
starts a stopped one again, whether the user or an orchestrator directive asks.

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

Each running node, and each task worktree being prepared, holds a `GraphActivity` lease
that shows the session `InProgress` until the driver settles the pass that ran it,
including between a node and the dependent it unblocks. The lease's recovery operation
never blocks graph claims.

A run turns terminal before settlement stores its response, so hosts sample
`GraphExecutor::unsettled_executions` before reading progress and report those nodes as
running. A finished run without a response that no live executor owns, such as after a
restart or a failed store, stays failed until an explicit retry.

See [Run Worker](@/docs/core-components/execution-components/run-worker.md) for budgets
and [Execution Graphs](@/docs/architecture/execution-graphs.md#static-dispatch) for the
design reasons.
