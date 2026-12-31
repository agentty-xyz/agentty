# ag-release

Release tooling: `ag-release` plans and packages GitHub releases of Cargo workspaces,
and decides and runs this repository's published-crate checks (`release-gate`,
`semver-checks`). Its release sources are `apps/ag-release/src/release/`.

## Boundaries

- Keep the release sources project-agnostic: every project-specific value comes from
  `[workspace.metadata.release]` or `cargo metadata`. Name test fixtures neutrally.
  `release-gate` and `semver-checks` are this repository's own checks and stay outside
  `src/release/`.
- Put each command's logic in a focused module and register its CLI dispatch in
  `apps/ag-release/src/main.rs`.
- Keep commands suitable for local and CI use, and failures observable through a failing
  process exit status.
- For workflows with multiple filesystem or process calls, inject a mockable boundary
  and test the orchestration without live side effects.

## Release

- `apps/ag-release/README.md` is the public contract. Update it in the same change as
  any configuration key, command, plan JSON field, or artifact name.
- Derive artifact file names only in `apps/ag-release/src/release/artifact.rs`.
- The generated workflow's `plan` job is a required check in adopting repositories: keep
  its name and keep it running on every pull request and merge-queue check. Validate
  every configured value the workflow embeds in
  `apps/ag-release/src/release/workflow_config.rs`, and keep `${{ }}` expressions out of
  `run:` scripts by passing them through `env:`.
- Installers record `ag-release` as their provider in the install receipt, which
  programs that read receipts match. Keep that name when changing the tool's own name or
  location.
- `semver-checks` runs from the `cargo-semver-checks` hook and `release-gate` from
  `.github/workflows/published-crates.yml`. List the sources of both in `CHECK_INPUTS`
  in `apps/ag-release/src/release_gate.rs`.
