# `ag-sync-types`

The values, limits, and pure rules that Sync's stores and readers compute alike. Sync is
the record of the work happening in a project: tasks filed under milestones that agents
and people take, note on, and finish.

- **Values.** What a task, a milestone, an event, a roadmap, and a status are as JSON.
- **Limits.** The length and count limits their text and lists keep.
- **Rules.** The cleaning applied to untrusted text, and the rules that decide a change
  of dependencies, links, blocks, forecasts, repositories, ideas, and usage reports.

The crate holds data, names, and decisions only: no I/O, clock, storage, or transport.
The [`ag-sync`](https://github.com/agentty-xyz/agentty/tree/main/crates/ag-sync) crate
builds the service on it.

## Install

```sh
cargo add ag-sync-types --git https://github.com/agentty-xyz/agentty
```

From a release that publishes the crate, `cargo add ag-sync-types` is enough.
