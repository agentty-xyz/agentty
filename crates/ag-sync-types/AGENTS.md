# ag-sync-types

The values, limits, and pure rules of Sync, the record of a project's tasks and
milestones: what each is as JSON, the limits their text and lists keep, the cleaning of
untrusted text, and the decisions that every store and front end must compute alike.

## Boundaries

- Keep the crate to data, names, limits, and pure rules: no I/O, clock, storage,
  transport, async runtime, or Agentty types. A caller passes in the time, the read of
  the project, and every other input a rule decides by.
- Keep request bodies, routes, and account-keyed responses out. They belong to the
  program that serves them; this crate holds only what a store, a rule, or a reader of
  Sync's answers shares.
- Pin every serialized shape byte for byte in the tests: `src/model_test.rs` and
  `src/error_test.rs` for the values and codes, each rule's `_test.rs` for its decisions
  and the text of its refusals. Callers store and exchange these shapes, so add a field
  as optional with a default and never rename or retype one.
- Keep fixtures synthetic: invented projects, people, and repositories under
  `src/fixtures/`.
- Keep doc comments on every public item; they are the contract of each rule.

## Integration

- Consult `crates/ag-sync-types/src/lib.rs` for the module list. `limit` holds every
  limit, `text` the cleaning every value passes through, and `model` the values the
  other modules build.
