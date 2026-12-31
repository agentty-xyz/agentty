<div align="center">

<h1>Agentty</h1>

![NPM Version](https://img.shields.io/npm/v/agentty)
[![codecov](https://codecov.io/gh/agentty-xyz/agentty/graph/badge.svg?token=YRGKGTM0HP)](https://codecov.io/gh/agentty-xyz/agentty)
[![Postsubmit](https://github.com/agentty-xyz/agentty/actions/workflows/postsubmit.yml/badge.svg?branch=main)](https://github.com/agentty-xyz/agentty/actions/workflows/postsubmit.yml)

[![Quality gate status](https://sonarcloud.io/api/project_badges/measure?project=agentty-xyz_agentty&metric=alert_status)](https://sonarcloud.io/summary/new_code?id=agentty-xyz_agentty)
[![Bugs](https://sonarcloud.io/api/project_badges/measure?project=agentty-xyz_agentty&metric=bugs)](https://sonarcloud.io/summary/new_code?id=agentty-xyz_agentty)
[![Code Smells](https://sonarcloud.io/api/project_badges/measure?project=agentty-xyz_agentty&metric=code_smells)](https://sonarcloud.io/summary/new_code?id=agentty-xyz_agentty)
[![Duplicated Lines (%)](https://sonarcloud.io/api/project_badges/measure?project=agentty-xyz_agentty&metric=duplicated_lines_density)](https://sonarcloud.io/summary/new_code?id=agentty-xyz_agentty)
[![Coverage](https://sonarcloud.io/api/project_badges/measure?project=agentty-xyz_agentty&metric=coverage)](https://sonarcloud.io/summary/new_code?id=agentty-xyz_agentty)

Agentty is a set of open-source tools for agentic development, built with Rust: a
terminal ADE for running AI coding agents, and the harness, router, and record of work
behind it, which also compose in your own applications. Start with the product you need.

[Products](#products) · [Documentation](#documentation) · [Contributing](#contributing)
· [License](#license)

</div>

______________________________________________________________________

## Products

### Apps

- **[Agentty ADE](https://agentty.xyz/docs/getting-started/overview/)** (`agentty`): the
  terminal ADE (Agentic Development Environment). **Its development has ended, and
  v0.26.0 is its last release.** It runs AI coding agents in sessions, each on its own
  Git worktree branch, and shows every session's output and diff for review before you
  merge. It needs [Git](https://git-scm.com/) and a signed-in agent CLI (Codex, Claude,
  or Antigravity) or a model for its built-in harness agent.
  [Install it](https://agentty.xyz/docs/getting-started/installation/) with
  `npm install -g agentty`, then see its
  [workflow](https://agentty.xyz/docs/usage/workflow/),
  [supported agents](https://agentty.xyz/docs/agents/backends/), and
  [headless runs](https://agentty.xyz/docs/usage/headless-runs/).
- **[Agentty Harness](apps/ag-harness-cli/README.md)** (`ag-harness`): a terminal chat
  with a model over a repository, with an unstable `serve` protocol for clients.
- **[Agentty Sync](apps/sync/README.md)** (`sync-server`): Sync's self-hosted server.
  Sync is the record of the work in a project, as tasks under milestones that agents
  take, note, and finish over MCP; run it
  [locally](https://agentty.xyz/docs/sync/local/) or on
  [Fly.io](https://agentty.xyz/docs/sync/fly/).
- **[Agentty Vision](apps/vision/README.md)** (`agentty-vision`): a read-only review of
  a pull request by a model of your choice, posted from a GitHub Actions job through
  [its action](actions/vision/README.md);
  [add it](https://agentty.xyz/docs/vision/setup/) to a repository.
- **[Testty](apps/testty/README.md)** (`testty`): a framework for end-to-end tests of
  terminal apps through a real PTY.
- **[Agentty Usage](apps/ag-usage/README.md)** (`ag-usage`): reports the tokens and time
  that Claude Code runs used to their Sync tasks, from Claude Code's local records.
- **[Agentty Release](apps/ag-release/README.md)** (`ag-release`): plans and packages
  GitHub releases of the binaries in a Cargo workspace, for any project.

### Libraries

- **[`ag-harness`](crates/ag-harness/README.md)**: a Rust library for LLM agents with
  typed answers, deny-by-default tools, and durable sessions.
- **[`ag-router`](crates/ag-router/README.md)**: one Rust API for structured chat, tool
  calls, and embeddings across model providers.
- **[`ag-sync`](crates/ag-sync/README.md)**: Sync's core library: model, rules, MCP
  tools, and stores, for embedding in your own server.
- **[`ag-vision`](crates/ag-vision/README.md)**: the review core of Agentty Vision, a
  read-only pull-request reviewer on any model, for embedding in your own program.

Sync, Vision, Agentty Usage, and Agentty Release have no release yet, so they install
from source, as their guides describe. The
[package list](https://agentty.xyz/docs/project/packages/) lists the other `ag-*` crates
these tools share.

## Documentation

The full documentation is at [agentty.xyz/docs](https://agentty.xyz/docs/):

- [Getting started](https://agentty.xyz/docs/getting-started/): installation and
  concepts.
- [Usage](https://agentty.xyz/docs/usage/): workflow, keybindings, and headless runs.
- [Agents & Models](https://agentty.xyz/docs/agents/backends/): backends, permissions,
  authentication, and models, with the built-in
  [harness agent](https://agentty.xyz/docs/agents/harness-agent/).
- [Harness and Router](https://agentty.xyz/docs/harness/): the harness command, library,
  and Python client, model providers and local servers, and the router.
- [Agentty Sync](https://agentty.xyz/docs/sync/): the model, tools, stores, and
  configuration, with guides to running it locally and on Fly.io.
- [Agentty Vision](https://agentty.xyz/docs/vision/): setup, models, limits, and
  configuration of the pull-request reviewer.
- [Testty](https://agentty.xyz/docs/testty/),
  [Agentty Usage](https://agentty.xyz/docs/ag-usage/), and
  [Agentty Release](https://agentty.xyz/docs/ag-release/): install each and try a first
  example.
- [Agentty Project](https://agentty.xyz/docs/project/): packages, installation, the
  hosted platform, contributing, and security.
- [Architecture](https://agentty.xyz/docs/architecture/) and
  [core components](https://agentty.xyz/docs/core-components/), including the
  programmatic session API's
  [tasks](https://agentty.xyz/docs/core-components/durable-components/task/) and
  [execution graphs](https://agentty.xyz/docs/core-components/durable-components/execution-graph/).

> [!WARNING]
>
> The tools other than Agentty ADE are in active development. Releases follow Semantic
> Versioning, but the current `0.y.z` series may still introduce breaking changes.
> Always review and verify the changes Agentty proposes or applies in your repositories
> before you rely on them.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for contribution guidance.

## License

[Apache-2.0](LICENSE)
