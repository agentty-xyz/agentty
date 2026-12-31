+++
title = "Agentty Project"
description = "What Agentty is, the tools it holds and which of them have a release, and where to find the project's packages, platform, contributing, and security pages."
weight = 11
sort_by = "weight"
template = "docs-page.html"
[extra]
overview = true
+++

<a id="project-overview"></a> Agentty is a set of open-source tools for agentic
development, written in Rust and licensed under
[Apache-2.0](https://github.com/agentty-xyz/agentty/blob/main/LICENSE). You install only
the tools you want; all of them live in
[one repository](https://github.com/agentty-xyz/agentty).

<!-- more -->

## Tools

<a id="project-tools"></a>

| Tool                                                                                            | What it does                                                   | Released |
| ----------------------------------------------------------------------------------------------- | -------------------------------------------------------------- | -------- |
| [Agentty ADE](@/docs/getting-started/overview.md)                                               | Runs AI coding agents in sessions, from the terminal           | Yes      |
| [Agentty Harness](https://github.com/agentty-xyz/agentty/blob/main/crates/ag-harness/README.md) | Runs an LLM agent with typed answers and deny-by-default tools | Yes      |
| [Router](https://github.com/agentty-xyz/agentty/blob/main/crates/ag-router/README.md)           | Calls models of many providers through one Rust API            | Yes      |
| [Agentty Sync](@/docs/sync/_index.md)                                                           | Records the work in a project, for agents over MCP             | No       |
| [Agentty Vision](@/docs/vision/_index.md)                                                       | Reviews a pull request with a model of your choice             | No       |
| [Testty](@/docs/testty/_index.md)                                                               | Tests terminal apps end to end                                 | Yes      |
| [Agentty Usage](@/docs/ag-usage/_index.md)                                                      | Reports what Claude Code runs used to their Sync tasks         | No       |
| [Agentty Release](@/docs/ag-release/_index.md)                                                  | Packages GitHub releases of a Cargo workspace                  | No       |

A tool without a release is installed from source.
[Installation and Releases](@/docs/project/installation.md) has the command for each.

Agentty is in active development. Releases follow Semantic Versioning, but the current
`0.y.z` series may still introduce breaking changes.

## Where to Read Next

- [Installation and Releases](@/docs/project/installation.md): how to install each tool,
  and how a release is made.
- [Packages](@/docs/project/packages.md): what each package in the repository owns.
- [Hosted Platform](@/docs/project/hosted-platform.md): Vision and Sync run for you.
- [Contributing](@/docs/project/contributing.md): how to propose a change.
- [Testability Boundaries](@/docs/project/testability-boundaries.md): how the packages
  are tested without live services.
- [Rule Enforcement](@/docs/project/rule-enforcement.md): where project rules are
  checked.
- [Managing Docs with Zola](@/docs/project/managing-docs-with-zola.md): how these pages
  are written.

## Security

<a id="project-security"></a> Report a suspected vulnerability privately, never in a
public issue, as the
[security policy](https://github.com/agentty-xyz/agentty/blob/main/SECURITY.md)
describes. The policy also says which versions get fixes.
