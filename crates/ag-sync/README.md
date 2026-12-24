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
  one `owner/name` and its commit, and `snapshot::LocalCheckouts` serves configured
  directories. `ModelPlanner::with_snapshots` lets the planner read the repositories the
  idea's project lists.

The crate reads no configuration, environment, or process state. To run Sync as a
server, install the
[`sync-server`](https://github.com/agentty-xyz/agentty/tree/main/apps/sync) binary; to
embed it, compose the crate in your own program.

## Install

```sh
cargo add ag-sync --git https://github.com/agentty-xyz/agentty
```

From a release that publishes the crate, `cargo add ag-sync` is enough.

To test how your program answers when its store fails, enable the `test-utils` feature
in your `[dev-dependencies]` and use `store::test_support::FailingStore`.
