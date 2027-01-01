# testty

Published Rust-native TUI E2E framework and language-agnostic `testty` CLI.

## Public API

- Keep renderer plumbing private.
- Treat `apps/testty/tests/public_api.rs` as the compatibility tripwire. Update it
  deliberately with public-surface changes; an intentional break takes the release
  `skills/bump-version/SKILL.md` selects for a breaking change (a minor release while
  the version is 0.x).
- Preserve the layered assertion API: `match_*` returns structured `MatchResult` for
  composition, while `assert_*` and `recipe::expect_*` remain panic adapters.
- Preserve existing `#[non_exhaustive]` guarantees; compatibility tests must destructure
  those types with rest patterns and fallback arms.

## Boundaries

- Keep CLI verbs thin: parse and validate in `apps/testty/src/main.rs`, then delegate to
  the library.
- In tests, inject snapshot update mode through `SnapshotConfig::with_update_mode()`; do
  not mutate process-global environment variables.
- Keep proof-backend geometry and rendering plumbing internal unless it is intentionally
  added to the curated public API.

## Integration

- Use PTY assertions for terminal semantics and VHS captures for visual artifacts.
  Follow `apps/testty/README.md` and `apps/testty/docs/README.md` for host examples.

## Documentation

Document public API and CLI changes in `apps/testty/README.md` and framework docs;
record breaking changes in `apps/testty/docs/upgrading.md`.

`testty` shares the workspace version and release. Do not version or publish it
independently.
