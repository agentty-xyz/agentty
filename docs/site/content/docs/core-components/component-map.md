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
  G -->|nodes read and add notes| D
  T -->|each attempt uses| O
  G -->|task-conversation node| T
  G -->|fresh node| R
  G -->|node captures| A[Agent Definition]
  T -->|role-aware task captures| A
  E -->|standalone node kind| TW[Task Worktree]
  G -->|settlements for the chat| SO[Session Orchestration]
  TW -.->|draft pull requests| NP[Node Pull Request]
```

A [session](@/docs/core-components/durable-components/session.md) is the owner of almost
every other record. See
[Durable Components](@/docs/core-components/durable-components/_index.md) for each one.

## Graph Machinery

```mermaid
flowchart TD
  U[User or session API]
  subgraph CP[Control plane]
    G[Command Gateway]
  end
  subgraph EX[Execution components]
    O[Orchestrator]
    X[Graph Driver and Executor]
    GR[Graph Resources]
    L[Worker lanes]
  end
  subgraph DC[Durable components]
    P[(Proposal)]
    EG[(Execution Graph)]
    TW[(Task Worktree)]
    SD[(Session Document)]
    SO[(Session Orchestration)]
    NP[(Node Pull Request)]
  end
  U -->|/graph and graph controls| G
  O -->|node directives| G
  O -->|start and expand| P
  G -->|approves| P
  P -->|publishes| EG
  G -->|launch and resume| X
  X -->|claims nodes| EG
  X -->|slots and gates| GR
  X -->|runs nodes on| L
  X -->|reserves and creates| TW
  L -->|read and add notes| SD
  EG -.->|settlements| SO
  SO -->|brief| O
  TW -.->|records only| NP
```

A `/graph` request or an orchestrator directive enters through the gateway, an approved
proposal publishes a graph, and its driver dispatches ready nodes under shared limits.
Node pull request records exist, but nothing writes them yet.

- **Control plane:** the
  [Command Gateway](@/docs/core-components/control-plane/command-gateway.md) admits
  graph controls from the terminal, the session API, and the orchestrator's allowlist.
- **Execution components:** the
  [Orchestrator](@/docs/core-components/execution-components/orchestrator.md) turns chat
  into directives; the
  [Graph Executor](@/docs/core-components/execution-components/graph-executor.md) and
  its driver run nodes on worker lanes under
  [Graph Resources](@/docs/core-components/execution-components/graph-resources.md).
- **Durable components:** the
  [Execution Graph](@/docs/core-components/durable-components/execution-graph.md) and
  its proposal,
  [Task Worktree](@/docs/core-components/durable-components/task-worktree.md),
  [Session Document](@/docs/core-components/durable-components/session-document.md),
  [Session Orchestration](@/docs/core-components/durable-components/session-orchestration.md),
  and
  [Node Pull Request](@/docs/core-components/durable-components/node-pull-request.md).

See [Execution Graphs](@/docs/architecture/execution-graphs.md) for the design reasons.
