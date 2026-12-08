# xtask

Deterministic Rust-based workspace maintenance tasks.

## Boundaries

- Put each task's logic in a focused module and register its CLI dispatch in
  `xtask/src/main.rs`.
- Keep commands suitable for local and CI use.
- For workflows with multiple filesystem or process calls, inject a mockable boundary
  and test the orchestration without live side effects.

## Integration

- Keep task failures observable through a failing process exit status. Do not treat
  unreadable inputs as successful empty results.
- Register repository checks in `.pre-commit-config.yaml` so local and CI callers use
  the same task. Cover invocation behavior in process-level integration tests.

## Release

`xtask release` plans and packages GitHub releases of Cargo workspaces; its sources are
`xtask/src/release/`.

- Keep sources project-agnostic: every project-specific value comes from
  `[workspace.metadata.release]` or `cargo metadata`. Name test fixtures neutrally.
- `xtask/README.md` is the public contract. Update it in the same change as any
  configuration key, command, plan JSON field, or artifact name.
- Derive artifact file names only in `xtask/src/release/artifact.rs`.
- The generated workflow's `plan` job is a required check in adopting repositories: keep
  its name and keep it running on every pull request and merge-queue check. Validate
  every configured value the workflow embeds in `xtask/src/release/workflow_config.rs`,
  and keep `${{ }}` expressions out of `run:` scripts by passing them through `env:`.
- Installers record `ag-release` as their provider in the install receipt, and Agentty
  matches it. Keep that name when changing the tool's own name or location.

## Documentation

Keep the relevant `skills/` workflows aligned with maintenance tasks and
`docs/site/content/docs/architecture/change-recipes.md` aligned with migration guidance.
