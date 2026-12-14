# ag-sync

The core of Sync, the record of the work happening in a project: tasks filed under
milestones that agents and people take, note on, and finish. It holds the domain rules,
the use cases of the service, the `Store` port with an in-memory, a SQLite, and a
Postgres store, and the ports a program supplies for what the core does not own. The
values, limits, and pure rules every store and reader computes alike live in
`ag-sync-types`.

## Boundaries

- Keep the crate to the domain, the service, the store port, the MCP server, and the
  ports below. A program that embeds Sync composes them: it chooses the store, the
  clock, the random source, and each adapter. The core reads no configuration,
  environment, or process state, and names no host or hosting provider. It names a model
  provider only through `planner::choice`, where a configured `provider/model` selects
  an `ag-harness` preset. Accounts are GitHub identities and agent sessions reach the
  use cases through MCP, so both appear in names and docs; anything else about an
  account service stays behind a port.
- `src/domain` holds every rule as pure functions. A store calls them inside its own
  atomic operation and never reimplements one. Rules that every store must compute alike
  belong to `ag-sync-types`; the domain calls them, maps their refusals, and adds none
  of its own.
- `src/store.rs` is the `Store` port. Every change the contract calls atomic is one
  method that an adapter runs as one operation under the project's lock, appending its
  events in the same step. A project is named by its `ProjectAccess`, and an adapter
  finds it only for a member, so a project the caller is not a member of does not exist
  for it.
- `src/store/memory.rs` is the in-memory store. `src/store/contract_test` holds the
  scenarios every adapter runs against a fresh store of its own, so the adapters cannot
  drift apart: add a scenario there before adding behavior to a store. The in-memory,
  SQLite, and Postgres stores each run all of them.
- `src/store/sqlite` is the SQLite store, everything Sync keeps in one file on one
  machine. Each port method is one transaction that reads the rows it concerns, runs
  unchanged on the in-memory store over them, and writes back the rows that changed. A
  new thing the in-memory store keeps needs its column or table here and a new numbered
  file in `migrations/sqlite`, embedded with `sqlx::migrate!` and applied by
  `SqliteStore::open`; a row the tables lack is dropped on the next write. Vectors are
  blobs compared in Rust, with no index.
- `src/store/postgres.rs` is the Postgres store. Its schema is the numbered files of
  `migrations/`, embedded with `sqlx::migrate!` and applied when the store connects; the
  first, `001_baseline.sql`, creates every table a new installation starts with. Never
  edit, renumber, or remove a migration once a release has shipped it: a database that
  applied one refuses to start against a changed file, so add a new file and its line to
  the pins in `src/store/postgres_test/applied_test.rs`. The `check-migrations` hook
  enforces this for every crate that crates.io lists and every crate that cannot be
  published there. `src/store/postgres_test/schema_test.rs` checks the baseline against
  the schema snapshot in `schema_catalog.txt`. Queries are checked at run time, never
  with `query!`, and a database error keeps only its `SQLSTATE`.
- `src/roster.rs` holds the roster's use cases, with its rules in
  `src/domain/roster.rs`: the members a self-hosted Sync names and the static tokens
  each holds. A member has no GitHub account, so the store issues its identifier from
  2^40 (`FIRST_ID`, above every GitHub identifier) and never issues it again; its tokens
  act as the account that identifier fills. Only an operator manages the roster, so no
  MCP tool or route reaches it, and a token is answered once, when it is created,
  because the store keeps its hash. A login is unique whatever its letter case, and
  removing a member who belongs to a project is refused. `migrations/002_roster.sql` and
  `migrations/sqlite/002_roster.sql` only add its tables.
- A milestone closes by itself inside `finish_task` and `cancel_task` when no task under
  it is left open (`domain::milestone::automatic_closure`), recording a notice for its
  owner in `closure_notices` (`migrations/003_closure_notices.sql` and
  `migrations/sqlite/003_closure_notice.sql`). `src/question_notices.rs` delivers both
  kinds of notice.
- A worker is one machine's harness that reports its resources with `report_worker`, in
  a pool of its account's workers (`domain::worker`, with its rules in
  `ag_sync_types::worker`). It belongs to the account, not to a project, so its store
  methods take a `github_id`, and the tool is registered outside
  `with_project_arguments` and refused for a project-scoped token. The store keeps the
  latest report per account and lowercase name, and counts the account's workers under
  the account's lock (`migrations/004_workers.sql` and
  `migrations/sqlite/004_worker.sql`). A claim may name one of its account's workers,
  checked by `domain::claim::check_worker` against the names a store reads in the
  claim's own step, and a worker's running tasks are the account's live claims that name
  it, which `Store::worker_claims` reads (`migrations/005_claim_worker.sql` and
  `migrations/sqlite/005_claim_worker.sql`).
- `src/service.rs` holds the use cases. It reads time and randomness through the `Clock`
  and `Entropy` ports and serves no HTTP or MCP endpoint and holds no database.
- `src/mcp.rs` and `src/mcp` hold the MCP tools, prompts, and instructions an agent's
  client receives, and `src/http` serves them at `/mcp/{project_key}` and `/mcp` over
  stateless Streamable HTTP. The endpoint checks the token before any MCP handling: a
  stored token is checked here, and a signed one only through `http::SignIn`, which the
  program supplies. The texts a model reads are instructions: list each in
  `evaluations/inventory.toml`, which `src/mcp/inventory_test.rs` compares.
- A port is a trait with a fake used by the tests: `notifier::Notifier` delivers a
  question notice and a milestone-closed notice, `planner::Planner` plans an idea,
  `embedding::Embedder` turns text into a vector, and `access::AccessTokens` verifies a
  credential the core cannot check. A missing port switches its feature off; it never
  changes another rule.
- `planner::PlanningScope` is the host's say over which projects plan; without one,
  every project does while a planner runs (`SyncService::plans`). A project that does
  not plan lists no idea tool, refuses every idea use case with `Refusal::PlanningOff`,
  and has its waiting ideas failed by the worker with no model run. The operator's
  commands treat every project as one that plans.
- `src/embedding/worker.rs`, `src/planner/worker.rs`, and `src/question_notices.rs` are
  the background workers: each is one task a program starts and wakes with a `Notify`.
  `embedding::routed::Routed` embeds through any `ag-router` embedding provider. The
  planner's guide, read-only tools, and answer schema are instructions a model reads:
  list each in `evaluations/inventory.toml`, which `src/planner/inventory_test.rs`
  compares. `planner::worker::Worker` takes the oldest `submitted` idea and runs the
  `Planner` on it for up to `MAX_ATTEMPTS`, backing off between attempts after a
  retryable failure; an idea left `planning` past its lease, which `Timing::lease`
  derives from the time limits and backoffs, is returned to `submitted` or, once
  `idea::MAX_RUNS` runs have taken it, `failed`. A final failure, or a proposal the
  project cannot apply, fails the idea at once. A proposal is never applied: the owner's
  accept does that. The worker logs identifiers and counts, never an idea's text, a
  proposal, or a failure's reason. A host supplies the `Planner` that runs them:
  `planner::model::ModelPlanner` runs them on any `provider/model` through `ag-harness`,
  the crate's only use of it, which the execution-boundary check allows. It adds the
  harness's types around the read-only tools and nothing else; the tools and the answer
  check stay harness-free.
- A failure the store reports as `SyncError::Internal` is only logged, so it never
  carries task text, a token, or a credential.
- Keep fixtures synthetic: invented projects, people, and repositories. The Postgres
  tests connect to the throwaway server of `container/test-db.sh start`, each in a
  database of its own, and fail without it.

## Integration

- `apps/sync` builds the `sync-server` binary, the self-hosted program that composes
  this crate. It holds no rule: it reads flags and `SYNC_*` variables, picks the store
  (Postgres, SQLite, or in memory), the embedding model, and the planner (off when
  neither `SYNC_PLANNER_MODEL` nor `SYNC_PLANNER_API_KEY` is set; a key alone, or a
  model of a provider that needs a key without one, refuses to start), starts the
  workers, and serves the router. Its `member`, `token`, `project`, `idea`, and
  `decision` commands are the operator's, each calling a use case of this crate and
  printing the answer; a rule they need goes here first. `sync-server model fetch`
  downloads the local embedding model.
- Consult `crates/ag-sync/src/lib.rs` for the module list. `body` holds what the use
  cases take and answer, `notice` what a notifier delivers, and `ag-sync-types` the
  values they carry.
- Add a store adapter by running every scenario of `store::contract` against it, as
  `store/memory_test.rs` does. The suite is crate-private, so an adapter in another
  crate cannot run it yet.
