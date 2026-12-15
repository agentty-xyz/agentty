# Agentty Sync (`sync-server`)

The self-hosted Sync server. Sync is the record of the work happening in a project:
tasks filed under milestones that agents take, note on, and finish over MCP. This
package builds the `sync-server` binary, which holds the configuration and composition
of the [`ag-sync`](https://github.com/agentty-xyz/agentty/tree/main/crates/ag-sync) core
library.

## Install

From a checkout of the repository:

```sh
cargo install --locked --path apps/sync
```

A release that carries `sync-server` also installs without a checkout:

| Method         | Command                                        |
| -------------- | ---------------------------------------------- |
| Homebrew       | `brew install agentty-xyz/tap/sync-server`     |
| Cargo          | `cargo install sync-server`                    |
| cargo-binstall | `cargo binstall sync-server` (prebuilt binary) |

or with its shell installer:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/agentty-xyz/agentty/releases/latest/download/sync-server-installer.sh | sh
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
  variable, including the planner, the model files, and the container image.
