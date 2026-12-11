# ag-sync-server

The self-hosted Sync binary, `ag-sync`: configuration and composition of the `ag-sync`
core library, which owns every rule, and nothing else.

## Boundaries

- Keep rules, stores, MCP tools, and workers in `crates/ag-sync`. This package reads the
  command line and environment, chooses the store and the embedding model, starts the
  workers, and serves the router.
- Serve MCP only: no web pages, no account service. A credential the core cannot check
  needs a port the core defines, not code here.
- Every flag has a `SYNC_*` environment variable and a `--help` line. A secret, such as
  a database URL or a key, never reaches a log line, an error, or a message, and a flag
  that takes one points to the variable in its help.
- The local embedding model is the default and needs no key. `model.sha256` pins its
  files at the revision `ag-router` loads; change the two together, and check them with
  `ag-sync model fetch`. Any other `ag-router` embedding provider is chosen by
  `provider/model` in the configuration.
- No planner is configured here yet: the model-backed planner needs `ag-harness`, which
  the execution boundary keeps out of this package.

## Integration

- Test configuration, the model files, and the runtime with unit tests that use fakes
  and a tiny model fixture. Test the built binary in `tests/process.rs` against SQLite
  and the Postgres of `container/test-db.sh start`, with a restart that loses nothing.
- Fixtures stay synthetic and no test reaches an external service: the model mirror and
  the remote embedding API are loopback fakes.
