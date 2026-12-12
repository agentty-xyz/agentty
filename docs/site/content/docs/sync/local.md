+++
title = "Run Sync on Your Machine"
description = "Install the Sync server from source, start it on SQLite or on Postgres in a container, add a member and a token, and connect an agent to its MCP tools."
weight = 0
+++

<a id="sync-local"></a> This guide takes you from nothing installed to an agent calling
Sync's tools on one machine. It uses a project called `acme` and a member called
`alice`; use your own names. The other pages explain the choices: this one only says
what to run.

<!-- more -->

## Install

<a id="sync-local-install"></a>

You need a [Rust toolchain](https://rustup.rs) and a checkout of the repository. Build
and install the server from it:

```bash
git clone https://github.com/agentty-xyz/agentty.git
cd agentty
cargo install --locked --path apps/sync
sync-server --version
```

The package installs one binary, `sync-server`, into Cargo's `bin` directory, which must
be on your `PATH`. Once a release carries the server, you can install it without the
checkout, with Homebrew, `cargo install`, `cargo binstall`, or the release's shell
installer; each method is listed in the `sync-server` package's `README.md`.

## Fetch the Embedding Model

<a id="sync-local-model"></a>

Search compares meanings with a small embedding model that runs on your machine. It is
not part of the binary: download it once, into the directory `--model-dir` names
(`models` in the current directory by default).

```bash
sync-server model fetch
```

The command checks each file against a checksum and keeps files that are already there.
Run the server from the same directory, or pass the same `--model-dir` to `serve`. To
use no model, or one behind an API, see
[Embeddings](@/docs/sync/configuration.md#sync-config-embedding);
`--embedding-model off` starts the server without the files.

## Start on SQLite

<a id="sync-local-sqlite"></a>

SQLite keeps the whole record in one file, which is the right store for one machine.
Start the server on a file in the current directory:

```bash
sync-server serve --sqlite sync.db
```

It creates the file, listens on `127.0.0.1:8788`, and logs JSON lines until you stop it
with `Ctrl-C`. Leave it running and open a second terminal in the same directory. The
`sync-server` commands there open the same file, act, and exit; the running server sees
their writes at once.

## Add a Member, a Project, and a Token

<a id="sync-local-members"></a>

Sync has no sign-in. You add people to its roster with commands, and each member's
agents authenticate with a [token](@/docs/sync/administration.md#sync-admin-tokens).

```bash
sync-server member add alice --sqlite sync.db
sync-server project create acme --name "Acme" --owner alice --repository acme/app --sqlite sync.db
export AGENTTY_SYNC_TOKEN=$(sync-server token create alice --name laptop --sqlite sync.db)
```

The project starts with an onboarding milestone and one task. `--repository` names the
GitHub repository the work happens in, as `owner/name`. The token is printed on standard
output, so the last line keeps it in a variable; Sync stores only its hash and cannot
show it again. If you lose it, revoke it and create another, as
[Tokens](@/docs/sync/administration.md#sync-admin-tokens) describes.

## Connect an Agent

<a id="sync-local-connect"></a>

Give the agent client the project's address, `http://127.0.0.1:8788/mcp/acme`, and the
token as a bearer credential. With Claude Code:

```bash
claude mcp add --transport http local-sync http://127.0.0.1:8788/mcp/acme \
  --header "Authorization: Bearer $AGENTTY_SYNC_TOKEN"
claude mcp list
```

The list shows `local-sync` as connected. Start a session in any directory and ask it to
use the server, for example: "Call `project_context` on `local-sync` and tell me which
task is ready to take." The answer names the onboarding task. From here the agent claims
tasks, adds notes, and finishes them, and every tool is described in
[MCP Endpoint and Tools](@/docs/sync/mcp.md). Other clients, and the `/mcp` address that
one checked-in configuration can share across projects, are in
[Connect an Agent](@/docs/sync/mcp.md#sync-mcp-connect).

## Use Postgres Instead

<a id="sync-local-postgres"></a>

Choose Postgres when you already run it, or when several servers share one record. It
needs the `pgvector` extension, so start a Postgres 17 container that includes it with
[Podman](https://podman.io) (`docker` takes the same arguments):

```bash
podman run --detach --name sync-server-postgres \
  --publish 127.0.0.1:5432:5432 \
  --volume sync-server-pgdata:/var/lib/postgresql/data \
  --env POSTGRES_USER=sync --env POSTGRES_PASSWORD=change-me \
  --env POSTGRES_DB=sync \
  docker.io/pgvector/pgvector:0.8.0-pg17-bookworm
until podman exec sync-server-postgres pg_isready --host 127.0.0.1 --username sync; do
  sleep 1
done
```

Replace the sample password with your own. Stop the SQLite server, then start the server
and run every command on the URL instead of a file. Put the URL in the
`SYNC_DATABASE_URL` variable rather than a flag, because it holds the password:

```bash
export SYNC_DATABASE_URL=postgres://sync:change-me@127.0.0.1:5432/sync
sync-server serve
```

The server creates the `vector` extension and the schema at start. In the second
terminal, export the same variable and repeat the commands of
[the previous section](#sync-local-members) without `--sqlite sync.db`. Postgres is a
different record from the SQLite file, so its members, projects, and tokens start empty.
Point the client at the new token the same way.

To remove the container and its data once you are done, run
`podman rm --force sync-server-postgres` and `podman volume rm sync-server-pgdata`. See
[Postgres](@/docs/sync/stores.md#sync-stores-postgres) for TLS and the role the URL
needs.

## Add a Planner Model (Optional)

<a id="sync-local-planner"></a>

Without a planner, the server takes no idea: `submit_idea` and `get_idea` are not
listed. To turn ideas into proposed milestones and tasks, start the server with a model
and a key for its API; setting one without the other stops the start. This runs a model
served by Ollama or another local OpenAI-compatible server, which takes any placeholder
key:

```bash
export SYNC_PLANNER_MODEL=openai-compatible/<model>
export SYNC_PLANNER_API_KEY=placeholder
sync-server serve --sqlite sync.db
```

`openai-compatible` talks to `http://127.0.0.1:11434/v1` unless you set
`SYNC_PLANNER_BASE_URL`. The model's context must hold the planner's context limit,
128,000 tokens by default; lower `SYNC_PLANNER_CONTEXT_TOKENS` for a smaller model. For
a hosted model, set `SYNC_PLANNER_MODEL` to `<provider>/<model>` and
`SYNC_PLANNER_API_KEY` to your own key, read from a secret store rather than typed into
a file or a command; the providers are listed under
[Planner](@/docs/sync/configuration.md#sync-config-planner). The server logs which model
it plans with. The idea's text and what the planner reads of the project go to the
model's provider. To let the planner read your local checkouts too, set
`SYNC_PLANNER_CHECKOUTS` to `owner/name=directory` pairs, as
[Planner](@/docs/sync/configuration.md#sync-config-planner) describes.

Have an agent call `submit_idea`, then list and read the idea as the project's owner:

```bash
sync-server idea list acme --sqlite sync.db
sync-server idea show acme <idea-id> --sqlite sync.db
```

When the idea is `proposed`, `sync-server idea accept` files its milestone and tasks,
and `sync-server idea reject` turns it down.
[Ideas and the Planner](@/docs/sync/planner.md) describes the proposal, the limits on a
run, and what accepting creates.

## Where to Read Next

- [Members, Tokens, and Operator Commands](@/docs/sync/administration.md): add teammates
  and revoke tokens.
- [Configuration](@/docs/sync/configuration.md): every flag and variable, and the
  container image.
- [Stores](@/docs/sync/stores.md): what each store means and how to back it up.
