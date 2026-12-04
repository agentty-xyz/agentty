# ag-forge

Provider-neutral forge review-request orchestration and remote parsing.

## Boundaries

- Keep shared contracts and dispatch provider-neutral; isolate CLI arguments, payloads,
  and parsing in provider adapters.
- Expose normalized forge types to callers, never provider wire formats.
- Name the repository on every forge CLI command (`--repo`, an API path, or `GH_REPO`)
  and never give a command a working directory: the runner starts each one in an empty
  directory of its own with a neutral Git environment, because a worktree's Git
  configuration is writable by agents.

## Integration

- Inject `ReviewRequestClient` into host workflows; compose `RealReviewRequestClient` at
  the host boundary and use `test-utils` mocks for deterministic consumers.
- Use the remote detection and normalized inputs/results from this crate. Hosts own
  authentication setup and user-facing workflow policy; adapters own CLI translation.
- Consult `crates/ag-forge/src/client.rs` for the public operation contracts.

## Documentation

Keep `docs/site/content/docs/usage/forge-authentication.md` aligned with every supported
forge family and CLI. Update `docs/site/content/docs/usage/workflow.md` when publication
or review-comment behavior changes.
