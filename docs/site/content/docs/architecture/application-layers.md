+++
title = "Application Layers"
description = "Ownership map of the terminal ADE: the agentty package, the crates it is built from, and the application layers with their rules."
weight = 3
+++

<a id="architecture-application-layers"></a> This guide maps the terminal ADE's packages
and the `agentty` application layers to their responsibilities, so contributors can
choose the module a change belongs in. For file-level detail, read the module docstrings
directly. [Packages](@/docs/project/packages.md) covers the rest of the repository.

<!-- more -->

## ADE Packages

| Package        | Responsibility                                                    |
| -------------- | ----------------------------------------------------------------- |
| `agentty`      | Application composition and TUI                                   |
| `ag-agent`     | CLI, app-server, and native harness adapters; policy enforcement  |
| `ag-clipboard` | Host clipboard reads                                              |
| `ag-contracts` | Transport-independent execution types and interfaces              |
| `ag-forge`     | GitHub/GitLab review requests and comments                        |
| `ag-git`       | Worktrees, captured diff parsing, sync, rebase, merge, lease push |
| `ag-protocol`  | Response schemas, parsing, prompt envelopes                       |
| `ag-runtime`   | Adapter composition and dispatch                                  |
| `ag-scheduler` | Shared session admission                                          |
| `ag-session`   | Session models, policies, catalog, lifecycle API                  |
| `ag-store`     | Persistence contracts, SQLite adapters, migrations                |
| `ag-tui-text`  | Markdown, forge HTML, terminal diagrams and text layout           |
| `ag-worker`    | Scheduling, cancellation, heartbeats, recovery, execution policy  |

`ag-worker` re-exports what a host needs to compose execution, such as
`dispatch_sandbox_helper` and `HarnessCostCap`, so an application depends on neither
`ag-runtime` nor `ag-agent`; see the
[Execution Boundary](@/docs/core-components/execution-components/execution-boundary.md)
and
[Run Worker](@/docs/core-components/execution-components/run-worker.md#execution-policy).

## Application Layers (`apps/agentty/src/`)

| Layer                | Owns                                                            |
| -------------------- | --------------------------------------------------------------- |
| `main.rs` / `lib.rs` | Bootstrap and composition                                       |
| `app/`               | Workflows, state transitions, event reduction, service adapters |
| `domain/`            | Pure Agentty entities and interaction policies                  |
| `infra/`             | External integrations behind injectable traits                  |
| `runtime/`           | Terminal and headless event loops, input dispatch               |
| `presentation/`      | Shared interaction, selection, editor, and viewport state       |
| `ui/`                | Snapshot projection, layout, and rendering                      |

## Layer Rules

- Keep workflow changes and shared command admission in `app/`, with external effects
  behind `infra/` traits. The command gateway owns admission; the worker owns execution
  ordering and settlement.
- Keep frontend-neutral session, task, Env, and workflow role contracts in `ag-session`
  and persistence in `ag-store`. Task attempts project execution state from worker-owned
  operations; task completion is explicit outcome acceptance.
- `ag-session` owns portable agent definitions and bundled defaults; the injected
  infrastructure catalog overlays repository definitions. Execution consumes captured
  definitions independently of their IDs.
- [Execution graph](@/docs/architecture/execution-graphs.md) ownership is split:
  `ag-protocol` owns model-authored proposals, `ag-session` pure validation, resolution,
  and result bindings, `ag-store` versions, evidence, and atomic admission, and
  `ag-worker` dispatch and resource leases. Agentty owns proposal approval, explicit
  launch, wakeups, and adapters into session workers; focused review owns its own graph
  construction. See
  [Graph Machinery](@/docs/core-components/component-map.md#graph-machinery) for how the
  pieces connect.
- Runtime converts presentation state into typed app requests and applies returned
  navigation effects. `app/` does not import runtime handlers or mutate `AppMode`.
- `App::view_snapshot()` supplies an immutable frontend view. UI projection cannot
  access concrete application services; runtime owns render caches and table viewports.
- Resolve the injected clock once per frame. Persist activity timestamps explicitly and
  apply the clock's UTC offset when grouping events, avoiding host-timezone dependence.
- Share semantic interaction calculations in `domain/` or `presentation/`; keep these
  independent of Ratatui rendering.

For example, resource accounting puts host sampling in `infra/`, scheduling and cache
invalidation in `app/`, totals in `domain/`, and display formatting in `ui/`. Node
worktree publishing keeps its pull-request check, forge calls, stacking, and restacking
in the `node_*` modules of `app/` and `app/session/workflow/`, and decides through the
stages and steps in `ag-session`; `task_worktree_integration.rs` frees the worktree of a
merged node. See
[Node Pull Request](@/docs/core-components/durable-components/node-pull-request.md).

See [Application Boundaries](@/docs/architecture/application-boundaries.md) for external
ports and [Change Recipes](@/docs/architecture/change-recipes.md) for contribution
paths.

## Worker-owned model execution

Application workflows submit session turns through `SessionRunClient` and isolated
utilities through `RunClient`; applications configure workers rather than construct
adapters. See
[Execution](@/docs/core-components/execution-components/execution-boundary.md) for the
dependency rule and execution contract.
