+++
title = "Core Components"
description = "The components that power Agentty and how they connect."
weight = 10
sort_by = "weight"
in_search_index = false
[extra]
unlisted = true
+++

Agentty's core has three groups: a control plane that admits work, execution components
that run model work, and durable components that survive restarts. Application workflows
and the TUI sit on top of them.

- [Component Map](@/docs/core-components/component-map.md): how the groups and their
  components connect, including the
  [graph machinery](@/docs/core-components/component-map.md#graph-machinery).
- [Control Plane](@/docs/core-components/control-plane/_index.md): command admission and
  shared capacity.
- [Execution Components](@/docs/core-components/execution-components/_index.md): run
  workers, the agent runtime, harnesses, LLMs, and the graph executor, resources, and
  orchestrator.
- [Durable Components](@/docs/core-components/durable-components/_index.md): persisted
  project, conversation, execution, and graph records.
