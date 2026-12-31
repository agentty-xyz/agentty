# Agentty Sync (`sync-server`)

The self-hosted Sync server. Sync is the record of the work happening in a project:
tasks filed under milestones that agents take, note on, and finish over MCP. This
package builds the `sync-server` binary, which holds the configuration and composition
of the [`ag-sync`](https://github.com/agentty-xyz/agentty/tree/main/crates/ag-sync) core
library.

## Install

Agentty Sync has no release yet. Install it from a checkout of the repository:

```sh
cargo install --locked --path apps/sync
```

## Run

The local embedding model is not part of the binary. Download it once, then serve:

```sh
sync-server model fetch
sync-server serve --sqlite sync.db
```

- [Run Sync on Your Machine](https://agentty.xyz/docs/sync/local/) and
  [Deploy Sync to Fly.io](https://agentty.xyz/docs/sync/fly/): from install to a
  connected agent.
- [Configuration](https://agentty.xyz/docs/sync/configuration/): every flag and
  variable, including the model files and the container image.
