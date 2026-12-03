+++
title = "Durable Components"
description = "Persisted project, conversation, and execution records."
weight = 3
sort_by = "weight"
+++

Durable components describe saved data that remains available across application
restarts. Workflows write these records through persistence repositories; workers retain
responsibility for execution ordering and recovery. See the
[Component Map](@/docs/core-components/component-map.md#durable-components) for how they
relate.

- [Message](@/docs/core-components/durable-components/message.md): typed, ordered
  session history used for transcript display and conversation replay.
- [Project](@/docs/core-components/durable-components/project.md): repository identity
  and shared configuration for related sessions.
- [Session](@/docs/core-components/durable-components/session.md): conversation,
  lifecycle, and workspace context for ongoing work.
- [Operation](@/docs/core-components/durable-components/operation.md): durable tracking
  for session workflow execution.
- [Run](@/docs/core-components/durable-components/run.md): isolated utility model
  execution and its outcome.
- [Task](@/docs/core-components/durable-components/task.md): desired outcome and
  explicit attempts to advance it within a session.
- [Execution Graph](@/docs/core-components/durable-components/execution-graph.md):
  validated node snapshots, their executions, and exact results.
- [Agent Definition](@/docs/core-components/durable-components/agent-definition.md):
  reusable instructions and restrictions captured by tasks and graph nodes.
- [Env](@/docs/core-components/durable-components/env.md): the session-owned workspace
  where turns execute.
- [Task Worktree](@/docs/core-components/durable-components/task-worktree.md): a
  standalone graph node's own worktree and branch, with its owner, base, state, and
  size.
- [Session Document](@/docs/core-components/durable-components/session-document.md):
  shared notes that a session's graph nodes read and add to.
- [Session Orchestration](@/docs/core-components/durable-components/session-orchestration.md):
  the call pool, directives, and settlement events of an orchestrated session's chat.
- [Node Pull Request](@/docs/core-components/durable-components/node-pull-request.md):
  records for the draft pull request of a task worktree's branch and a session's publish
  decision (no publish decision is recorded yet, so no worktree is pushed).
