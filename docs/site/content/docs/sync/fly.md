+++
title = "Deploy Sync to Fly.io"
description = "Build the sync-server self-host image on Fly.io, keep its record in SQLite on a volume or in Managed Postgres, check the health probe, create the first token, and connect an agent."
weight = 1
+++

<a id="sync-fly"></a> This guide deploys the `sync-server` self-host image to
[Fly.io](https://fly.io) as one app with one machine. It uses an app called `my-sync`,
an organization called `<org>`, and a region called `<region>`; use your own. The other
pages explain the choices: this one only says what to run. To try Sync on one machine
first, follow [Run Sync on Your Machine](@/docs/sync/local.md).

<!-- more -->

You need:

- A Fly.io account and its command line, `flyctl`, also installed as `fly`, installed
  and signed in with `fly auth login`, as
  [Fly.io's installation guide](https://fly.io/docs/flyctl/install/) describes.
- A checkout of the repository. The image is not published, so Fly.io builds it from the
  repository's `container/sync-server.Containerfile`, which compiles the server and
  downloads the embedding model into the image.

```bash
git clone https://github.com/agentty-xyz/agentty.git
cd agentty
```

The notes on cost and on a volume's ownership follow Fly.io's documentation, which
changes: check its current documentation before you rely on them.

Run every command below in that checkout. The one file you create, `fly.toml`, holds no
secret, but belongs to your deployment: do not commit it to the repository.

## Choose a Store

<a id="sync-fly-store"></a>

The image chooses no store, so the app sets one, as [Stores](@/docs/sync/stores.md)
describes:

| Store    | Where the record lives                 | Section                                            |
| -------- | -------------------------------------- | -------------------------------------------------- |
| SQLite   | A file on a Fly volume, one machine    | [Deploy with SQLite](#sync-fly-sqlite)             |
| Postgres | A Managed Postgres cluster, `pgvector` | [Deploy with Managed Postgres](#sync-fly-postgres) |

SQLite is the simpler choice and suits one small team. A volume attaches to one machine
and is not replicated, so the app runs a single machine, and a lost volume loses the
record unless you have a snapshot or backup. Choose Postgres to keep the record outside
the machine.

## Deploy with SQLite

<a id="sync-fly-sqlite"></a>

Create the app, then a volume for the database in the region the app will run in
(`fly platform regions` lists them):

```bash
fly apps create my-sync --org <org>
fly volume create sync_data --app my-sync --region <region> --size 1 --yes
```

Write `fly.toml` in the repository root:

```toml
app = "my-sync"
primary_region = "<region>"

[build]
  dockerfile = "container/sync-server.Containerfile"
  ignorefile = "container/sync-server.containerignore"

[env]
  SYNC_SQLITE = "/var/lib/sync-server/sync.db"

[mounts]
  source = "sync_data"
  destination = "/var/lib/sync-server"

[http_service]
  internal_port = 8788
  force_https = true
  auto_stop_machines = "off"
  auto_start_machines = false
  min_machines_running = 1

  [[http_service.checks]]
    method = "GET"
    path = "/healthz"
    interval = "15s"
    timeout = "5s"
    grace_period = "20s"

[[vm]]
  size = "shared-cpu-1x"
  memory = "1gb"
```

What each part does:

- `[build]` builds the image from the repository's `Containerfile`, with its ignore
  file, so the build context holds only the sources the build reads.
- `SYNC_SQLITE` names the database file inside the image's `/var/lib/sync-server`
  directory, which the `[mounts]` section replaces with the volume. The image already
  listens on `0.0.0.0:8788`, which `internal_port` names.
- `auto_stop_machines = "off"` keeps the machine running. The server has background
  workers for embeddings, the planner, due reviews, and blocks that wait on a date, and
  a stopped machine would run none of them.
- The check calls the [`/healthz` probe](@/docs/sync/mcp.md#sync-mcp-addresses), which
  answers `ok` without a credential. Fly.io marks the machine unhealthy when it fails.
- The `[[vm]]` size is a starting point: a machine needs memory for the server and the
  embedding model. Raise `memory` if `fly logs` shows the process being killed, or set
  `SYNC_EMBEDDING_MODEL=off` in `[env]` to run without the model, as
  [Embeddings](@/docs/sync/configuration.md#sync-config-embedding) describes.

Check the file, then deploy it as one machine:

```bash
fly config validate --strict
fly deploy --ha=false
```

`fly config validate --strict` reads the file only. `fly deploy` sends the repository to
Fly.io's remote builder, builds the image, which takes several minutes, creates the
machine with the volume mounted, allocates the app's addresses, and waits for the health
check. Compiling the server can use several gigabytes of memory. If the build ends with
`signal: 9`, it was killed for lack of memory; `fly deploy --local-only` builds with
Docker on your machine instead, which needs the memory too.

## Check the Deployment

<a id="sync-fly-check"></a>

```bash
fly status --app my-sync
curl https://my-sync.fly.dev/healthz
```

The status lists one started machine with a passing check, and `curl` prints `ok`. The
logs show the store the server opened, the address it listens on, and the models it
uses, as JSON lines:

```bash
fly logs --app my-sync --no-tail
```

If the first deploy reports an unhealthy machine and the logs end with a permission
error on the database, the volume's directory does not belong to the image's
`sync-server` user. Start the machine, give the directory to that user once, and deploy
again:

```bash
fly machine start --app my-sync
fly ssh console --app my-sync -C "chown sync-server:sync-server /var/lib/sync-server"
```

## Add a Member, a Project, and a Token

<a id="sync-fly-members"></a>

Sync has no sign-in: the roster is managed with `sync-server` commands, as
[Members, Tokens, and Operator Commands](@/docs/sync/administration.md) describes. The
image carries the same binary, so run them in the machine with `fly ssh console`, whose
session has the machine's environment and so finds the store. The SQLite file belongs to
the `sync-server` user, so the commands run as that user and leave no file behind that
the server cannot write:

```bash
as_sync='setpriv --reuid=sync-server --regid=sync-server --init-groups'
fly ssh console --app my-sync -C "$as_sync sync-server member add alice"
fly ssh console --app my-sync -C "$as_sync sync-server project create acme --name Acme --owner alice --repository acme/app"
fly ssh console --app my-sync -C "$as_sync sync-server token create alice --name laptop"
```

The last command prints the token once, and Sync stores only its hash. Keep it out of
files and shell history:

```bash
read -rs AGENTTY_SYNC_TOKEN && export AGENTTY_SYNC_TOKEN
```

Paste the token at the prompt. If you lose it, revoke it and create another, as
[Tokens](@/docs/sync/administration.md#sync-admin-tokens) describes.

## Connect an Agent

<a id="sync-fly-connect"></a>

The address of a project is the app's host with `/mcp/<project>`. Fly.io terminates TLS
at its edge and passes plain HTTP to the server, which is what the server speaks, so the
agent uses `https`. With Claude Code:

```bash
claude mcp add --transport http my-sync https://my-sync.fly.dev/mcp/acme \
  --header "Authorization: Bearer $AGENTTY_SYNC_TOKEN"
claude mcp list
```

The list shows `my-sync` as connected. Ask a session to call `project_context` on it;
the answer names the onboarding task. [MCP Endpoint and Tools](@/docs/sync/mcp.md)
describes every tool, and [Connect an Agent](@/docs/sync/mcp.md#sync-mcp-connect) covers
other clients and the shared `/mcp` address.

## Deploy with Managed Postgres

<a id="sync-fly-postgres"></a>

Instead of a volume, keep the record in a
[Managed Postgres](https://fly.io/docs/postgres/) cluster in the same organization.
Create the app, then the cluster in a region that offers Managed Postgres, and enable
the `vector` extension that [search](@/docs/sync/search.md) needs:

```bash
fly apps create my-sync --org <org>
fly mpg create --name my-sync-db --org <org> --region <region>
fly mpg databases extensions enable vector --cluster <cluster-id>
```

`fly mpg create` prints the cluster's ID and connection string; `fly mpg list` shows the
ID again. The connection string reaches the cluster over your organization's private
network, from its apps; `fly mpg proxy` opens it from your machine. Use the cluster's
direct connection address, which its dashboard lists next to a pooled one, because the
server pools its own connections and migrates the schema when it connects. Store the URL
as a secret without putting it on a command line, and without deploying yet:

```bash
read -rs db_url
printf 'SYNC_DATABASE_URL="%s"\n' "$db_url" | fly secrets import --stage --app my-sync
unset db_url
```

Use the `fly.toml` above without its `[env]` and `[mounts]` sections: the app keeps no
file, so there is no volume to create. Deploy it as one machine, then check, add the
member, and connect an agent as in the sections above:

```bash
fly config validate --strict
fly deploy --ha=false
```

The operator commands need no `setpriv` here, because no file is written:

```bash
fly ssh console --app my-sync -C "sync-server member add alice"
```

[Postgres](@/docs/sync/stores.md#sync-stores-postgres) says what the database needs and
how TLS follows the URL.

## Add a Planner Model (Optional)

<a id="sync-fly-planner"></a>

To turn ideas into proposed milestones and tasks, give the app a planner model and the
key of its API, as [Planner](@/docs/sync/configuration.md#sync-config-planner) lists.
The model is not a secret, so add it to the `[env]` section of `fly.toml`; the key is
one, so it goes in a secret, read from the prompt:

```toml
  SYNC_PLANNER_MODEL = "<provider>/<model>"
```

```bash
read -rs key
printf 'SYNC_PLANNER_API_KEY="%s"\n' "$key" | fly secrets import --stage --app my-sync
unset key
```

Both reach the machine at the next `fly deploy --ha=false`, and a key without a model
stops the server from starting. Add `SYNC_PLANNER_EFFORT` to `[env]` to set the
reasoning depth. The idea's text and what the planner reads of the project go to the
model's provider.

## TLS and Your Own Domain

<a id="sync-fly-tls"></a>

`force_https` redirects plain HTTP, and the app answers on `my-sync.fly.dev` with a
certificate Fly.io manages. To serve it from your own domain, request a certificate and
create the DNS records the command prints:

```bash
fly certs add sync.example.com --app my-sync
fly certs check sync.example.com --app my-sync
```

Then give agents the new address in place of `my-sync.fly.dev`.

## Update, Back Up, and Remove

<a id="sync-fly-operate"></a>

To move to a newer checkout, pull it and run `fly deploy --ha=false` again. The server
migrates the store when it starts, before it listens, and the volume or the cluster is
kept.

Fly.io takes scheduled snapshots of volumes by default, and Managed Postgres has its own
backups, but plan your own copy of anything you cannot lose. For SQLite,
[Stores](@/docs/sync/stores.md#sync-stores-sqlite) says what to copy and when.

`fly apps destroy my-sync` removes the app and its volume with the whole record. Destroy
a Managed Postgres cluster separately, from its dashboard or with `fly mpg destroy`.

## Cost

<a id="sync-fly-cost"></a>

A deployment is billed for what it keeps running: the machine for the time it runs, at
the rate of its size and memory; the volume for the gigabytes it provisions, and its
snapshots for what they store; or a Managed Postgres cluster at the rate of its plan.
Addresses are billed too: a shared address is free, and a dedicated IPv4 address is
optional and is not. Rates and free allowances change, so read
[Fly.io's pricing](https://fly.io/docs/about/pricing/) and, for Postgres, its
[Managed Postgres pricing](https://fly.io/docs/postgres/#pricing) before you deploy, and
`fly status` and the dashboard show what is running.

## Where to Read Next

- [Configuration](@/docs/sync/configuration.md): every flag and variable, and the
  container image.
- [Members, Tokens, and Operator Commands](@/docs/sync/administration.md): add teammates
  and revoke tokens.
- [Stores](@/docs/sync/stores.md): what each store means and how to back it up.
