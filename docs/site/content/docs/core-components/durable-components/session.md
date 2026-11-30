+++
title = "Session"
description = "Persistent conversation and workspace context for ongoing work."
weight = 3
+++

A Session holds the conversation and workspace context for work within a
[project](@/docs/core-components/durable-components/project.md). Its saved state
includes execution preferences, lifecycle progress, and its relationship to the working
branch and workspace.

## Connections

```mermaid
flowchart LR
  P[Project] -->|groups| S[Session]
  S -->|history| M[Message]
  S -->|workflow actions| O[Operation]
  S -->|desired outcomes| T[Task]
  S -->|graphs| G[Execution Graph]
  S -->|shared notes| D[Session Document]
  S -->|workspace identity| E[Env]
  S -->|standalone node workspaces| TW[Task Worktree]
  S -->|orchestrated chat| SO[Session Orchestration]
  TW -.->|draft pull requests| NP[Node Pull Request]
  S -->|one serial queue| W[Run Worker]
```

## Ownership

<a id="execution-environment"></a> A session owns its
[messages](@/docs/core-components/durable-components/message.md),
[operations](@/docs/core-components/durable-components/operation.md),
[tasks](@/docs/core-components/durable-components/task.md),
[execution graphs](@/docs/core-components/durable-components/execution-graph.md),
[session document](@/docs/core-components/durable-components/session-document.md),
[session orchestration](@/docs/core-components/durable-components/session-orchestration.md),
and [node pull request](@/docs/core-components/durable-components/node-pull-request.md)
records; deleting the session deletes them. It also owns the
[Env](@/docs/core-components/durable-components/env.md) its turns execute in and its
[task worktrees](@/docs/core-components/durable-components/task-worktree.md), including
provisioning, branch operations, and cleanup.

## Continuity

Messages preserve the session's history, while operations track workflow execution. A
session can span many turns and operations; it is not a single execution attempt.

Saved context remains available after restart. Interrupted execution is reconciled by
the [worker](@/docs/core-components/execution-components/run-worker.md), rather than
automatically repeated.
