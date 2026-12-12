# `ag-sync`

Sync's core: the record of the work happening in a project, which agents and people read
and change through tasks filed under milestones.

- **Domain and service.** The rules and the use cases of the record, as pure functions
  and a service that reads time and randomness through ports.
- **Stores.** One `Store` port with an in-memory, a SQLite, and a Postgres store that
  run the same scenarios.
- **MCP.** The tools, prompts, and instructions an agent's client receives, served over
  stateless Streamable HTTP behind access tokens.
- **Ports.** Delivery of notices, planning of ideas, embedding of text, snapshots of a
  project's repositories, and verification of extra credentials are supplied by the
  program that embeds the crate. A port left out switches its feature off and changes no
  rule. `planner::model::ModelPlanner` plans ideas on any `provider/model` through
  `ag-harness`.
- **Repository snapshots.** `snapshot::RepositorySnapshots` answers a read-only tree of
  one `owner/name` and its commit, or why it cannot. `snapshot::LocalCheckouts` serves
  configured directories, and `snapshot::tool` reads a snapshot with `list_files`,
  `read_file`, and `search_text`, which stay inside its root.
  `ModelPlanner::with_snapshots` offers them to the planner, which then reads only the
  repositories the idea's project lists, takes at most three snapshots a run, and drops
  them when it ends.

The crate reads no configuration, environment, or process state. To run Sync as a
server, install the [`ag-sync-server`](https://crates.io/crates/ag-sync-server) binary
`ag-sync`; to embed it, compose the crate in your own program.

## Install

```sh
cargo add ag-sync
```
