# ag-session

Frontend-neutral session models and programmatic lifecycle API.

## Boundaries

- Keep TUI state, SQLite rows, Git mechanics, agent workers, and forge clients in host
  adapters behind `SessionBackend`.
- Keep `SessionService` an owned, cloneable capability over a thread-safe backend;
  background callers must not borrow a frontend.
- Extend the API with explicit request and result types rather than host-specific
  managers.
- `SessionStatus::can_transition_to()` is the canonical lifecycle graph. Update it and
  its tests instead of duplicating transitions in callers or prose.

## Integration

- Hosts implement `SessionBackend` and construct `SessionService` from a shared backend
  handle. Consumers use the service without borrowing application state.
- Submit durable turns through the durable message API rather than the live-chat queue.
  Preserve complete session lookup and complete question-set answers.
- Consult `crates/ag-session/src/service.rs` for request and lifecycle contracts.

## Documentation

Keep `docs/site/content/docs/usage/workflow.md` aligned with lifecycle behavior. Update
`docs/site/content/docs/architecture/runtime-flow.md` only for a new channel, owner, or
ordering or recovery guarantee.
