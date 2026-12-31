+++
title = "Architecture"
description = "Design and architecture references for Agentty internals."
weight = 11
sort_by = "weight"
in_search_index = false
[extra]
unlisted = true
+++

<a id="architecture-overview"></a> <a id="architecture-introduction"></a> Design and
architecture references for Agentty runtime flow, module ownership, testability
boundaries, orchestration, and change paths.

## Architecture Topics

- [Runtime Flow](@/docs/architecture/runtime-flow.md) explains the event loop, session
  execution, background work, and recovery.
- [Application Layers](@/docs/architecture/application-layers.md) maps the ADE's crates
  and `agentty` layers to their responsibilities.
- [Change Recipes](@/docs/architecture/change-recipes.md) gives architecture-safe change
  paths for common contribution scenarios.
- [Application Boundaries](@/docs/architecture/application-boundaries.md) documents
  trait boundaries and deterministic testing guidance for external integrations.
- [Harness Design](@/docs/harness/design.md) documents the native model loop, durable
  sessions, tools, and provider transports.
- [Execution Graphs](@/docs/architecture/execution-graphs.md) documents the design
  reasons behind graph snapshots, dispatch, exact result handoffs, and recovery.
