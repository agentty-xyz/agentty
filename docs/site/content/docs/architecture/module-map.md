+++
title = "Module Map"
description = "Layer-level ownership map for the workspace packages and the agentty application layers."
weight = 3
+++

<a id="architecture-module-map-introduction"></a> This guide maps the workspace packages
and the `agentty` application layers to their responsibilities so contributors can
quickly choose the correct module when implementing changes. For file-level detail, read
the module docstrings directly.

<!-- more -->

## Workspace Packages

| Package          | Responsibility                                                    |
| ---------------- | ----------------------------------------------------------------- |
| `ag-clipboard`   | Host clipboard reads                                              |
| `ag-contracts`   | Transport-independent execution types and interfaces              |
| `ag-evaluation`  | Prompt evaluation records, fingerprints, grading, comparison      |
| `ag-runtime`     | Adapter composition and dispatch                                  |
| `ag-scheduler`   | Shared session admission                                          |
| `ag-worker`      | Scheduling, cancellation, heartbeats, recovery, execution policy  |
| `ag-agent`       | CLI, app-server, and native harness adapters; policy enforcement  |
| `ag-forge`       | GitHub/GitLab review requests and comments                        |
| `ag-git`         | Worktrees, captured diff parsing, sync, rebase, merge, lease push |
| `ag-harness`     | Native model loop, tools, durable sessions                        |
| `ag-harness-cli` | Companion harness CLI                                             |
| `ag-instruction` | Instruction check: paths, links, aliases, hook names in guides    |
| `ag-layout`      | Repository layout check: `apps/` binaries, `crates/` libraries    |
| `ag-noise`       | Noise handshakes and encrypted sessions for remote control        |
| `ag-protocol`    | Response schemas, parsing, prompt envelopes                       |
| `ag-release`     | Release planning, packaging, workflow, and published-crate checks |
| `ag-relay`       | Embeddable remote-control relay: device streams and admission     |
| `ag-remote`      | Remote-control protocol, pairing, and the relay link              |
| `ag-router`      | Structured chat routing and provider transports                   |
| `ag-session`     | Session models, policies, catalog, lifecycle API                  |
| `ag-sqlite`      | Shared SQLite open, locked migration, and transaction helpers     |
| `ag-store`       | Persistence contracts, SQLite adapters, migrations                |
| `ag-sync`        | Sync domain, service, stores, MCP, roster, planner, snapshots     |
| `ag-sync-types`  | Sync values, limits, and pure rules for stores and front ends     |
| `ag-telemetry`   | Content-free spans, async trace context, and opt-in OTLP export   |
| `ag-tui-text`    | Markdown, forge HTML, terminal diagrams and text layout           |
| `ag-usage`       | Reporter of Claude Code runs' usage to their Sync tasks           |
| `ag-vision`      | Pull-request review core: prompt, tools, agent, body, GitHub API  |
| `ag-worktree`    | Collector of landed agent worktrees under `.claude/worktrees/`    |
| `agentty`        | Application composition and TUI                                   |
| `agentty-vision` | One-shot pull-request review binary for a GitHub Actions job      |
| `sync-server`    | Self-hosted Sync binary: serving, and member and token commands   |
| `testty`         | PTY assertions and visual recordings                              |

Packages that ship binaries (`agentty`, `agentty-vision`, `ag-harness-cli`,
`ag-release`, `ag-usage`, `sync-server`, `testty`, which also keeps its library) live
under `apps/` and libraries under `crates/`, except that `ag-harness` keeps its sandbox
helper binary under `crates/`; the layout check enforces that split. Logic more than one
package uses belongs in a library, and an app keeps only logic nothing else uses.
Repository maintenance checks are the root `xtask/` package; release planning,
packaging, the release workflow, and the published-crate checks are the `ag-release` app
under `apps/`. `ag-worker` re-exports what a host needs to compose execution, such as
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
invalidation in `app/`, totals in `domain/`, and display formatting in `ui/`. A
platform's Sync puts its HTTP routes in `infra/platform.rs`, what a request may say in
`domain/platform_sync.rs`, the start gate and task lifecycle in `app/platform_sync.rs`,
the Sync project each project names, and the picker that chooses it, in
`app/sync_project.rs`, the queue picker in `app/sync_queue.rs`, the MCP proxy that gives
agents the Sync tools in `infra/sync_mcp_proxy.rs`, the credential-free remote
`host/path` in `ag-forge`, the held task in `ag-store`, and the fenced milestone and
task context blocks of session turns in `ag-agent`. It is unrelated to project sync in
`app/sync.rs`. Node worktree publishing keeps its pull-request check, forge calls,
stacking, and restacking in the `node_*` modules of `app/` and `app/session/workflow/`,
and decides through the stages and steps in `ag-session`; `task_worktree_integration.rs`
frees the worktree of a merged node. See
[Node Pull Request](@/docs/core-components/durable-components/node-pull-request.md).

See [Testability Boundaries](@/docs/architecture/testability-boundaries.md) for external
ports and [Change Recipes](@/docs/architecture/change-recipes.md) for contribution
paths.

## Worker-owned model execution

Application workflows submit session turns through `SessionRunClient` and isolated
utilities through `RunClient`; applications configure workers rather than construct
adapters. See
[Execution](@/docs/core-components/execution-components/execution-boundary.md) for the
dependency rule and execution contract.
