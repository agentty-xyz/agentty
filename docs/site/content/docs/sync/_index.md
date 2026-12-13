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
    Operator["Operator"] -->|"sync-server member, token, project, idea, decision"| Service
    Endpoint --> Service["Service and rules"]
    Service --> Store[("Store: memory, SQLite, or Postgres")]
    Embedding["Embedding worker"] --> Store
    Planner["Planner worker"] --> Service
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
- An **idea** is free-form text a member submits. A planner proposes a milestone and
  tasks for it, and the project's owner accepts or rejects the proposal.

[Projects, Milestones, and Tasks](@/docs/sync/model.md) defines each of them.

## Start a Server

Build and install the server from a checkout of the repository, then serve an empty
record from a SQLite file:

```bash
git clone https://github.com/agentty-xyz/agentty.git
cd agentty
cargo install --locked --path apps/sync
sync-server model fetch
sync-server serve --sqlite sync.db
```

`sync-server model fetch` downloads the local embedding model that search uses by
default; run the server with `--embedding-model off` to skip it. In a second terminal,
add a member, create a project, and issue a token for the member's agents:

```bash
sync-server member add alice --sqlite sync.db
sync-server project create acme --name "Acme" --owner alice --repository acme/app --sqlite sync.db
sync-server token create alice --name laptop --sqlite sync.db
```

The last command prints the token once. Give it to an agent client as a bearer
credential for `http://127.0.0.1:8788/mcp`, as
[Connect an Agent](@/docs/sync/mcp.md#sync-mcp-connect) describes.

## Where to Read Next

- [Run Sync on Your Machine](@/docs/sync/local.md): a guide from install to an agent
  calling the tools.
- [Deploy Sync to Fly.io](@/docs/sync/fly.md): a guide to hosting the self-host image,
  on SQLite or Postgres.
- [Projects, Milestones, and Tasks](@/docs/sync/model.md): the record's model and rules.
- [Human Input and Standing Decisions](@/docs/sync/human-input.md): how a task asks a
  person and how an owner answers in advance.
- [MCP Endpoint and Tools](@/docs/sync/mcp.md): the address, the credentials, the
  prompts, and every tool.
- [Search and Embeddings](@/docs/sync/search.md): the duplicate guard, `search_tasks`,
  and the embedding models.
- [Ideas and the Planner](@/docs/sync/planner.md): turning an idea into a proposal.
- [Stores](@/docs/sync/stores.md): memory, SQLite, and Postgres.
- [Members, Tokens, and Operator Commands](@/docs/sync/administration.md): the
  `sync-server` commands that manage the roster.
- [Configuration](@/docs/sync/configuration.md): every flag and environment variable.
