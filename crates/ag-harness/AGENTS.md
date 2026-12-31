# ag-harness

Provider-neutral structured model turns, durable SQLite sessions, and bounded repository
tools, independent of any host's UI and orchestration.

## Boundaries

- `Model` is the object-safe application boundary; `ModelClient` owns the common request
  lifecycle, telemetry, and structured-output validation.
- Provider modules own configuration and capability policy. API-family modules own
  shared authentication, translation, and wire handling; keep their runtime types
  private.
- Keep network access behind the injectable client boundary.
- Keep SQLite, the native sandbox, OpenTelemetry, and provider clients behind their
  Cargo features, and keep features additive. Builds without default features must stay
  warning-free and fully covered by their own tests; `clippy-ag-harness-features` and
  `coverage-ag-harness-features` check them.
- Keep repository access behind validated `Repository` and injectable `FileSystem`
  boundaries. Hosts own prompts, permissions, database location, and telemetry setup.

## Integration

- Use `Harness` for durable sessions or one-shot turns; implement `Model` to supply a
  provider. Follow `crates/ag-harness/README.md` for construction and usage examples.
- Deny tools by default. Repository tools require a trusted Git executable outside the
  containing worktree; comparisons additionally require a host-selected, pinned
  `ComparisonBase`.
- Give a text sent to a model a file in `src/template/` and a case in
  `crates/ag-harness/tests/evaluation/case.rs`, which also grades the texts of
  `ag-router`; `skills/evaluate-prompts/SKILL.md` describes both.
- Keep turn options explicit. Per-turn overrides must not silently replace session
  defaults.

## Invariants

- Validate every final response locally: against the request's output schema, or as
  bounded text for a request in text output mode.
- Return explicit errors for unsupported capabilities; never weaken the shared contract.
- Validate and retain provider metadata at construction.
- Keep response bodies and diagnostics bounded, and apply duration telemetry uniformly.
- Allow only one active turn per durable session. Persist each finished model response
  and tool result before continuing, and report completion only after the final messages
  are committed. Replay failed/interrupted turns only with their stop note, never as
  completed history. Durable write records describe past operations, not current
  filesystem state.

## SQLite Invariants

- Prefer checked SQLx query macros. Use `sqlx::query_as!` with named row structs for
  row-mapped reads, and keep `crates/ag-harness/.sqlx/` metadata current for offline
  builds. Regenerate it with `skills/regenerate-sqlx-metadata/SKILL.md`.

## Documentation

Keep `crates/ag-harness/README.md` a short, readable introduction with compiled
examples, `crates/ag-harness/docs/guide.md` aligned with the full public integration
contract, and `docs/site/content/docs/harness/design.md` aligned with runtime and
persistence boundaries. Preserve the public surface exercised by
`crates/ag-harness/tests/public_api.rs` when changing exports, and review every change
to `crates/ag-harness/public-api.txt` as an embedder-facing API change.
