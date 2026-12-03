+++
title = "Component Map"
description = "How Agentty's control plane, execution components, and durable components connect."
weight = 0
+++

Agentty's core has three groups: a control plane that admits work, execution components
that run model work, and durable components that survive restarts. Each component page
has its own diagram of direct connections.

## Layers

```mermaid
flowchart TD
  I[Initiator: terminal or session API]
  subgraph CP[Control plane]
    G[Command Gateway]
    S[Scheduler]
  end
  subgraph EX[Execution components]
    W[Run Worker]
    R[Agent Runtime]
    H[Harness]
    L[LLM]
  end
  subgraph DC[Durable components]
    D[(Saved records)]
  end
  I -->|submits command| G
  G -->|queues accepted work| W
  S -->|grants turn slots| W
  W -->|dispatches request| R
  R -->|selects adapter| H
  H -->|calls| L
  G -.->|saves admitted work| D
  W -.->|settles operations and runs| D
```

- **Control plane:** the
  [Command Gateway](@/docs/core-components/control-plane/command-gateway.md) admits
  commands from the terminal and the session API; the
  [Scheduler](@/docs/core-components/control-plane/scheduler.md) bounds concurrent
  session turns.
- **Execution components:** all model work follows the
  [execution boundary](@/docs/core-components/execution-components/execution-boundary.md)
  from [Run Worker](@/docs/core-components/execution-components/run-worker.md) through
  [Agent Runtime](@/docs/core-components/execution-components/agent-runtime.md) to a
  [Harness](@/docs/core-components/execution-components/harness.md) and its LLM.
- **Durable components:** workflows save admitted work before execution, and the worker
  settles it afterwards. Nothing is replayed automatically after a restart.

## Durable Components

```mermaid
flowchart TD
  P[Project] -->|groups| S[Session]
  S -->|history| M[Message]
  S -->|workflow actions| O[Operation]
  S -->|desired outcomes| T[Task]
  S -->|utility executions| R[Run]
  S -->|graphs| G[Execution Graph]
  S -->|shared notes| D[Session Document]
  S -->|workspace identity| E[Env]
  T -->|each attempt uses| O
  G -->|task-conversation node| T
  G -->|fresh node| R
  G -->|node captures| A[Agent Definition]
  T -->|role-aware task captures| A
```

A [session](@/docs/core-components/durable-components/session.md) is the owner of almost
every other record. The graph records, such as task worktrees and session orchestration,
appear in Graph Machinery below. See
[Durable Components](@/docs/core-components/durable-components/_index.md) for each one.

## Graph Machinery

```mermaid
flowchart TD
  U[User or session API] -->|/graph and graph controls| G[Command Gateway]
  G -->|approves| P[(Proposal)]
  P -->|publishes| EG[(Execution Graph)]
  G -->|launch and resume| X[Graph Driver and Executor]
  X -->|claims nodes| EG
  X -->|slots and gates| GR[Graph Resources]
  X -->|reserves and creates| TW[(Task Worktree)]
  X -->|runs nodes on| L[Worker lanes]
  L -->|read and add notes| SD[(Session Document)]
```

A `/graph` request enters through the gateway, and an approved proposal publishes a
graph whose driver dispatches ready nodes under shared limits. In an orchestrated
session the chat turn, also one the host starts on settled work, reads a brief of these
records and answers with directives, applied through the gateway or a store transaction;
see [Orchestrator](@/docs/core-components/execution-components/orchestrator.md). A
standalone node's branch is published as a draft pull request, restacked, and followed
up on by the host, but no publish decision is recorded yet, so no worktree gets that
far.

- **Control plane:** the
  [Command Gateway](@/docs/core-components/control-plane/command-gateway.md) admits
  graph controls from the terminal, the session API, and the orchestrator's allowlist.
- **Execution components:**
  [Graph Proposals and Replies](@/docs/core-components/execution-components/graph-proposals.md),
  the [Orchestrator](@/docs/core-components/execution-components/orchestrator.md), the
  [Graph Executor](@/docs/core-components/execution-components/graph-executor.md), and
  [Graph Resources](@/docs/core-components/execution-components/graph-resources.md).
- **Durable components:** the
  [Execution Graph](@/docs/core-components/durable-components/execution-graph.md),
  [Task Worktree](@/docs/core-components/durable-components/task-worktree.md),
  [Session Document](@/docs/core-components/durable-components/session-document.md),
  [Session Orchestration](@/docs/core-components/durable-components/session-orchestration.md),
  and
  [Node Pull Request](@/docs/core-components/durable-components/node-pull-request.md).

See [Graph Chat API](@/docs/core-components/execution-components/graph-chat-api.md),
[Graph Node API](@/docs/core-components/execution-components/graph-node-api.md), and
[Graph Service API](@/docs/core-components/execution-components/graph-service-api.md)
for the interfaces field by field, and
[Execution Graphs](@/docs/architecture/execution-graphs.md) for the design reasons.
