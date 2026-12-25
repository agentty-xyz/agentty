+++
title = "Stores"
description = "Where Sync keeps its record: SQLite for one machine, Postgres for a shared database, or memory for a trial run, and what each one needs."
weight = 8
+++

<a id="sync-stores"></a> Sync keeps everything in one store behind one interface: the
projects, members, tasks, claims, tokens,
[decisions](@/docs/sync/model.md#sync-model-decisions), the event log, and the vectors
of [search](@/docs/sync/search.md). The server runs on exactly one of three stores,
chosen at start, and every store applies the same rules, so a project behaves the same
on each.

<!-- more -->

## Choosing a Store

<a id="sync-stores-choose"></a>

| Store    | Flag and variable                           | Keeps data    | Use it for                                     |
| -------- | ------------------------------------------- | ------------- | ---------------------------------------------- |
| SQLite   | `--sqlite <FILE>`, `SYNC_SQLITE`            | In a file     | One machine, a small team, and most self-hosts |
| Postgres | `--database-url <URL>`, `SYNC_DATABASE_URL` | In a database | A database you already run, or several servers |
| Memory   | `--in-memory`, `SYNC_IN_MEMORY`             | Never         | Trying Sync out; everything is lost on stop    |

Set exactly one. The server refuses to start with none, so that a deployment that lost
its database setting cannot serve an empty record, and with more than one.

The commands that change the record from the shell, such as `sync-server member` and
`sync-server project`, take the same flags and act on a persistent store only. Point
them at the store the server uses. They run beside a running server: a write they make
is visible to it at once.

## SQLite

<a id="sync-stores-sqlite"></a>

`--sqlite sync.db` keeps the record in one file. The file and its directory are created
when they are missing, and the schema is created or migrated when the file opens, so
opening an existing file keeps what it holds, except for what
[Upgrades](#sync-stores-upgrades) names.

- Several processes can open one file, such as the server and an operator command. Their
  writes take turns, and a writer waits up to 30 seconds for the write lock.
- Every commit is durable before it answers.
- A new file is private to the account that creates it, and an existing file keeps the
  permissions you gave it.
- SQLite has no vector index, so a search compares the query's vector with the vectors
  of the project's tasks directly. That is exact, and it suits the thousands of tasks
  one project keeps.

Back up the file, with its `-wal` and `-shm` companions, while the server is stopped, or
with SQLite's own online backup.

## Postgres

<a id="sync-stores-postgres"></a>

`--database-url postgres://...` keeps the record in a Postgres database that only Sync
connects to. The URL holds the password, so prefer the `SYNC_DATABASE_URL` environment
variable to the flag, which every process on the host can see. The server never logs the
URL, and a URL that does not parse fails at startup without being quoted.

- The database needs the `pgvector` extension, which the first migration creates with
  `CREATE EXTENSION IF NOT EXISTS vector`. The role Sync connects as must be allowed to
  create it, or an administrator must create it first.
- The schema is created or migrated when the server connects, before it listens.
- TLS follows the URL and the server. Add `sslmode=require` or stronger to refuse a
  connection without it.
- Every change to a project is one transaction that first locks the project's row, so
  changes to one project follow each other, and a read of several statements sees one
  consistent state.
- The server holds at most 5 connections and closes one that was unused for 5 minutes.
- Plan for a database that stays awake. A running server reads the store even when
  nobody uses it: every minute with an
  [embedding model](@/docs/sync/search.md#sync-search-embeddings), which is on by
  default, and at least every 10 minutes without one. A database that pauses when unused
  rarely or never gets to, and may be billed as always on.

## Upgrades

<a id="sync-stores-upgrades"></a>

A newer server migrates a SQLite file or a Postgres database when it opens it. An older
server refuses to open a store that a newer one migrated, but one that is already
running does not notice the change and may write rows that the newer one misreads. Stop
the old server and back the store up before you start the new one.

A store from before [decisions](@/docs/sync/model.md#sync-model-decisions) were kept
gets one `person` decision for each task whose recorded answer is no older than its
forecast. The migration copies no other answer: not one that a standing decision gave,
and not one from before the forecast last changed. Every answer, event, and standing
decision stays as it was.

Opening a store that holds ideas, the requests an earlier build planned work from,
deletes every one of them and its events for good, whatever its state: only a backup
made before the upgrade holds them. The milestones and tasks an accepted idea created
stay. The other events keep their `seq`, so the log then has gaps, and in a SQLite file
new events can take the numbers of deleted ones at its end: a session that remembers a
`seq` from before the upgrade starts again from the latest one.

## Memory

<a id="sync-stores-memory"></a>

`--in-memory` keeps everything in the server's process. It is for trying Sync out: a
restart starts from an empty record, and the operator commands cannot reach it because
they run in another process.

## What Is Never Stored

<a id="sync-stores-secrets"></a>

A token, a claim id, and an API key are secrets. Sync keeps only the SHA-256 hash of a
token and of a claim id, and never stores the key of an embedding model: it is read from
the flag or the environment and held in memory. No log line holds a token, a claim id, a
key, a database URL, or the text of a task.
