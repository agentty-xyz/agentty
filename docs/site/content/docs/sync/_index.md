+++
title = "Agentty Sync"
description = "Sync is the record of the work in a project: tasks under milestones that agents claim, note on, and finish over MCP. Self-host it with the sync-server binary."
weight = 4
sort_by = "weight"
+++

<a id="sync-overview"></a> Sync is the record of the work happening in a project. Every
agent session takes a task from it before it changes code, so every other session can
see that the work is taken, and records its decisions, links, and outcome there. Agents
reach it over [MCP](@/docs/sync/mcp.md); people manage who may use it with the
`sync-server` command.

<!-- more -->

Three packages make up Sync:

| Package         | What it is                                                                              |
| --------------- | --------------------------------------------------------------------------------------- |
| `sync-server`   | The self-hosted server binary, which serves MCP and manages members.                    |
| `ag-sync`       | The core library: the rules, the use cases, the stores, the MCP tools, and the workers. |
| `ag-sync-types` | The values, limits, and pure rules that every store and reader computes alike.          |

```mermaid
flowchart LR
    Agent["Agent client"] -->|"MCP and a bearer token"| Endpoint["/mcp endpoint"]
    Operator["Operator"] -->|"sync-server member, token, project, idea, decision, review"| Service
    Endpoint --> Service["Service and rules"]
    Service --> Store[("Store: memory, SQLite, or Postgres")]
    Embedding["Embedding worker"] --> Store
    Planner["Planner worker"] --> Service
    Dates["Review and wait workers"] --> Store
    Planner -.->|"provider/model API"| Model["Planner model"]
```

## Concepts

- A **project** is a body of work done in one or more repositories. Its **members** read
  and change it.
- A **milestone** is a goal of the project. Every **task** is filed under an open
  milestone.
- A **claim** says one session holds one task. A task is done when its holder finishes
  it, with a summary and, usually, a pull request.
- A **checkpoint** stands for work that is not planned yet.
- A **spike** is a time-boxed experiment on a hypothesis that ends in a recorded
  outcome.
- An **idea** is free-form text a member submits. A planner proposes a milestone and
  tasks for it, and the project's owner accepts or rejects the proposal.

[Projects, Milestones, and Tasks](@/docs/sync/model.md) defines each of them.

## Start a Server

[Run Sync on Your Machine](@/docs/sync/local.md) takes you from installing `sync-server`
to an agent calling its tools, and [Deploy Sync to Fly.io](@/docs/sync/fly.md) hosts it.

## Where to Read Next

- [Projects, Milestones, and Tasks](@/docs/sync/model.md): the record's model and rules.
- [Human Input and Standing Decisions](@/docs/sync/human-input.md): how a task asks a
  person and how an owner answers in advance.
- [MCP Endpoint and Tools](@/docs/sync/mcp.md): the address, the credentials, the
  prompts, and every tool.
- [Search and Embeddings](@/docs/sync/search.md): the duplicate guard, `search_tasks`,
  and the embedding models.
- [Ideas and the Planner](@/docs/sync/planner.md): turning an idea into a proposal.
- [Project Health Review Schedules](@/docs/sync/reviews.md): how often each lens of a
  project's health is reviewed.
- [Stores](@/docs/sync/stores.md): memory, SQLite, and Postgres.
- [Members, Tokens, and Operator Commands](@/docs/sync/administration.md): the
  `sync-server` commands that manage the roster.
- [Configuration](@/docs/sync/configuration.md): every flag and environment variable.
