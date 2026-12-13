# Agentty Sync (`sync-server`)

The self-hosted Sync server. Sync is the record of the work happening in a project:
tasks filed under milestones that agents take, note on, and finish over MCP. This
package builds the `sync-server` binary, which holds the configuration and composition
of the [`ag-sync`](https://crates.io/crates/ag-sync) core library.

## Install

| Method         | Command                                                 |
| -------------- | ------------------------------------------------------- |
| Homebrew       | `brew install agentty-xyz/tap/sync-server`              |
| Cargo          | `cargo install sync-server`                             |
| cargo-binstall | `cargo binstall sync-server` (prebuilt binary)          |
| Container      | Build `container/sync-server.Containerfile` (see below) |

Or use the shell installer:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/agentty-xyz/agentty/releases/latest/download/sync-server-installer.sh | sh
```

Each GitHub release also attaches the binary's archives, one per supported macOS and
Linux target.

## Local embedding model

Sync embeds tasks with a local model by default. It is not part of the binary or its
archives: download it once into the model directory (`--model-dir` or `SYNC_MODEL_DIR`,
default `models`). The command checks every file against the SHA-256 checksums that ship
in `model.sha256` and keeps files that already check out:

```sh
sync-server model fetch
```

## Idea planner

The planner turns a submitted idea into a proposal on a model you choose. It is off
unless `SYNC_PLANNER_MODEL` (`provider/model`) is set, and every provider but
`openai-compatible` also needs `SYNC_PLANNER_API_KEY`; a local server needs no key.
`SYNC_PLANNER_BASE_URL` names the API when the provider has no endpoint of its own, and
`SYNC_PLANNER_EFFORT` (`low` to `max`) sets the reasoning depth of every request.
`SYNC_PLANNER_CHECKOUTS`, `owner/name=directory` pairs separated by commas, lets the
planner read those local checkouts; without it, the planner reads no repository. An
idea's text, the project's tasks, and the files the planner reads go to the chosen
model's provider.

Run `sync-server --help` and `sync-server serve --help` for every flag, each of which
has an environment variable of the same name.

## Container image

`container/sync-server.Containerfile` builds the server from the checkout and downloads
the model during the build, so the image starts without network access to the model's
source. The build stops when a downloaded file does not match its checksum. Run it from
the repository root:

```sh
podman build \
  --file container/sync-server.Containerfile \
  --ignorefile container/sync-server.containerignore \
  --tag sync-server .
```

The image runs `sync-server serve` as an unprivileged user and listens on
`0.0.0.0:8788`. It sets no store: choose exactly one, for example a Postgres URL in
`SYNC_DATABASE_URL`, or a SQLite file in the `/var/lib/sync-server` volume with
`SYNC_SQLITE`.

```sh
podman run --publish 8788:8788 --volume sync-server-data:/var/lib/sync-server \
  --env SYNC_SQLITE=/var/lib/sync-server/sync.db sync-server
```
