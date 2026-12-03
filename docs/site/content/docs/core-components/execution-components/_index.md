+++
title = "Execution Components"
description = "The worker-owned path every model request follows."
weight = 2
sort_by = "weight"
+++

Execution components run model work on behalf of application workflows.
[Graph Machinery](@/docs/core-components/component-map.md#graph-machinery) shows how the
graph components among them fit together.

- [Execution Boundary](@/docs/core-components/execution-components/execution-boundary.md):
  the mandatory path, its crates, and the dependency rule.
- [Run Worker](@/docs/core-components/execution-components/run-worker.md): admission,
  ordering, cancellation, recovery, and execution policy.
- [Agent Runtime](@/docs/core-components/execution-components/agent-runtime.md): adapter
  composition, dispatch, and provider lifecycle.
- [Harness](@/docs/core-components/execution-components/harness.md): the agent loop, the
  LLM behind it, and observed activity.
- [Graph Executor](@/docs/core-components/execution-components/graph-executor.md): how a
  ready graph node is claimed, placed, run on a worker lane, and settled.
- [Graph Resources](@/docs/core-components/execution-components/graph-resources.md): the
  shared limits a graph node must pass to start, and what each wait means.
- [Graph Proposals and Replies](@/docs/core-components/execution-components/graph-proposals.md):
  how a `/graph` request becomes a graph, and how chat replies reach waiting graph work.
- [Orchestrator](@/docs/core-components/execution-components/orchestrator.md): how an
  orchestrated session's chat turn reads its graphs and asks for graph actions.
- [Graph Chat API](@/docs/core-components/execution-components/graph-chat-api.md): the
  directives, brief, events, and routes between a session's chat and its graphs.
- [Graph Node API](@/docs/core-components/execution-components/graph-node-api.md): what
  a graph node receives in its prompt and settings, and what of its response the host
  reads.
- [Graph Service API](@/docs/core-components/execution-components/graph-service-api.md):
  the `SessionService` methods, store traits, and remote messages that drive graphs.
