+++
title = "Packages"
description = "What each package in the Agentty repository is responsible for: the programs, the libraries behind the tools, and the crates and checks they share."
weight = 2
aliases = [ "/docs/architecture/module-map/"]
+++

<a id="project-packages"></a> The repository is one Cargo workspace. Use this page to
find the package that owns a change; for file-level detail, read its module docstrings.

<!-- more -->

## Programs

<a id="project-packages-programs"></a> Packages under `apps/` build the programs.

| Package          | Responsibility                                                    |
| ---------------- | ----------------------------------------------------------------- |
| `ag-harness-cli` | Companion harness CLI                                             |
| `ag-release`     | Release planning, packaging, workflow, and published-crate checks |
| `ag-usage`       | Reporter of Claude Code runs' usage to their Sync tasks           |
| `agentty-vision` | One-shot pull-request review binary for a GitHub Actions job      |
| `sync-server`    | Self-hosted Sync binary: serving, and member and token commands   |
| `testty`         | PTY assertions and visual recordings                              |

The package `ag-harness-cli` builds the `ag-harness` command. `testty` keeps its library
in the same package.

## Libraries

<a id="project-packages-libraries"></a> These crates under `crates/` hold the logic of
the tools, for use in your own program:

| Package         | Responsibility                                                   |
| --------------- | ---------------------------------------------------------------- |
| `ag-harness`    | Native model loop, tools, durable sessions                       |
| `ag-router`     | Structured chat routing and provider transports                  |
| `ag-sync`       | Sync domain, service, stores, MCP, roster                        |
| `ag-sync-types` | Sync values, limits, and pure rules for stores and front ends    |
| `ag-vision`     | Pull-request review core: prompt, tools, agent, body, GitHub API |

## Shared Crates and Checks

<a id="project-packages-shared"></a>

| Package          | Responsibility                                                  |
| ---------------- | --------------------------------------------------------------- |
| `ag-evaluation`  | Prompt evaluation records, fingerprints, grading, comparison    |
| `ag-instruction` | Instruction check: paths, links, aliases, hook names in guides  |
| `ag-layout`      | Repository layout check: `apps/` binaries, `crates/` libraries  |
| `ag-sqlite`      | Shared SQLite open, locked migration, and transaction helpers   |
| `ag-telemetry`   | Content-free spans, async trace context, and opt-in OTLP export |
| `ag-worktree`    | Collector of landed agent worktrees under `.claude/worktrees/`  |

The remaining repository checks are the `xtask/` package at the root, and the GitHub
Action that runs Vision is `actions/vision`.

## Terminal ADE

<a id="project-packages-ade"></a> `agentty` and the crates only it uses are listed in
[Application Layers](@/docs/architecture/application-layers.md).

## Where Code Belongs

<a id="project-packages-layout"></a>

- `apps/` holds binaries and `crates/` holds libraries. A library never depends on an
  app. The one binary under `crates/` is the sandbox helper that `ag-harness` starts.
  The layout check enforces this.
- Logic that more than one package uses belongs in a library; an app keeps only what
  nothing else uses.
