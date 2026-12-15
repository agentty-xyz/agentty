# ag-sync

The core of Sync, the record of the work happening in a project: the domain rules, the
use cases of the service, the `Store` port with its in-memory, SQLite, and Postgres
stores, the MCP server, and the ports a program supplies for what the core does not own.
Describe a feature in its doc comments and in the pages under
`docs/site/content/docs/sync/`; add a line here only for a rule that spans modules.

## Boundaries

- A program that embeds Sync composes it: it chooses the store, the clock, the random
  source, and each adapter. The core reads no configuration, environment, or process
  state, and names no host or hosting provider. It names a model provider only through
  `planner::choice`. Accounts are GitHub identities and agent sessions reach the use
  cases through MCP, so both appear in names and docs; anything else about an account
  service stays behind a port.
- A port is a trait with a fake that the tests use, such as `planner::Planner` and
  `notifier::Notifier`. A port the program leaves out switches its feature off; it never
  changes another rule.
- `src/domain` holds every rule as a pure function. A store calls them inside its own
  atomic operation and never reimplements one. A rule that every store and reader must
  compute alike belongs to `ag-sync-types`; the domain calls it, maps its refusals, and
  adds none of its own.
- `src/service.rs` holds the use cases. It reads time and randomness only through the
  `Clock` and `Entropy` ports, serves no HTTP or MCP endpoint, and holds no database.
- Every change the `Store` contract calls atomic is one method that a store runs as one
  operation under the project's lock, appending its events in the same step. A store
  finds a project only for a member, so a project the caller is not a member of does not
  exist for it.
- The MCP endpoint checks the token before any MCP handling: a stored token against the
  store, and a signed one only through the `http::SignIn` the program supplies.
- `planner::model::ModelPlanner` is the crate's only run of a language model. It goes
  through `ag-harness`, which the `check-execution-boundary` hook allows for this crate.
  `planner::tool` and `planner::answer` stay harness-free.
- The planner worker logs identifiers and counts, never an idea's text, a proposal, or a
  failure's reason. A `SyncError::Internal` is logged, so it never carries task text, a
  token, a credential, or a claim id.
- The texts a model reads are instructions that this crate builds in Rust: the MCP
  server's instructions, tools, and prompts, and the planner's guides, tools, and answer
  schema. List each in `evaluations/inventory.toml`, which `src/mcp/inventory_test.rs`
  and `src/planner/inventory_test.rs` compare. The answers are listed as one file,
  `src/mcp/render.rs`.

## Stores

- `src/store/contract_test` holds the scenarios that every store runs against a fresh
  store of its own, so the stores cannot drift apart: add a scenario there before adding
  behavior to a store.
- Never edit, renumber, or remove a migration in `migrations/` or `migrations/sqlite/`
  once it is on `main`: a database that applied it refuses to start against a changed
  file. Add a new file, and for Postgres its line in the pins of
  `src/store/postgres_test/applied_test.rs`.
- Something new the in-memory store keeps needs its column or table and a new migration
  in `migrations/sqlite/`: the SQLite store drops a row its tables lack when it writes
  back.
- Both database stores check their queries at run time, never with `query!`, so a build
  needs no database.
- A change to a store, the `Store` port, a scenario, or a migration runs the Postgres
  store tests against the throwaway server that the manual-stage `test-db-start` hook
  starts (`CONTRIBUTING.md` has the command). They fail without it and never skip.
- Keep fixtures synthetic: invented projects, people, and repositories.

## Integration

- `apps/sync` builds `sync-server`, the self-hosted program that composes this crate. It
  holds no rule: a rule one of its commands needs goes here first.
- Consult `crates/ag-sync/src/lib.rs` for the module list.
- Add a store adapter by running every scenario of `store::contract` against it, as
  `src/store/memory_test.rs` does. The suite is crate-private, so an adapter lives in
  this crate.
