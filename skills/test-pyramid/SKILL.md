---
name: test-pyramid
description: Choose the cheapest test level that proves a behavior once, avoid duplicate coverage, and keep tests cheap to compile and run when adding, changing, reviewing, or consolidating tests.
---

# Test Pyramid

Use this skill whenever a change adds, edits, reviews, or removes tests. It decides
where a behavior is proven; root `AGENTS.md` still defines which gates must pass, and
`crates/AGENTS.md` defines how test files are written.

## Principle

Prove each behavior once, at the lowest level that can observe it. A higher level may
assert only what lower levels cannot see. Line and function coverage is satisfied by the
lowest test that reaches the code, never by adding a slower test.

## Levels

Pick the first level that can observe the behavior. Costs are approximate per-test
magnitudes from local macOS runs; Linux CI is cheaper, so slow fixtures hurt local
iteration most.

1. **Pure unit** (default, ≈15 ms, the nextest per-process floor). Domain rules,
   parsers, formatting, prompt rendering, reducers, and key-to-intent mapping over mode
   state. No database, Git, temporary directory, subprocess, or real time. Build state
   directly.
1. **Boundary unit**. Workflow orchestration through injected traits with `mockall`
   mocks or scripted worker facilities. Add an in-memory database only when persisted
   state is the subject, and a real Git repository only when Git behavior is the
   subject.
1. **Crate contract** (`crates/*/tests/` and `apps/*/tests/`). One test per public
   contract rule, using the crate's public API in process. Leave argument permutations
   and error branches to levels 1–2.
1. **CLI subprocess** (crate `tests/` that spawn the built binary, such as
   `apps/ag-harness-cli/tests/cli/main.rs`; ≈0.5–1 s). One test per command-line
   contract: arguments, exit status, and output streams. Keep parsing and branch logic
   below.

## Execution Policy

Test levels describe what a test proves. Local versus CI execution is a separate
decision: follow root `AGENTS.md` and the required procedure in
`skills/validate-changes/SKILL.md`. A manual gate is not another test level.

Gated suites hold only tests that need their environment; place everything else at one
of the levels. The native sandbox suite (`crates/ag-harness/tests/sandbox.rs`) runs in
its own serialized test group, and `crates/ag-harness/tests/evaluation/live.rs` calls a
live local model as ignored manual checks. Their hooks are defined in
`.pre-commit-config.yaml`.

## Compile Cost

Test code compiles with its crate. Put logic and its tests in the smallest owning crate.
Each top-level `tests/*.rs` file or `tests/<name>/main.rs` is a separate binary, and a
library edit rebuilds every binary linking that library. Add a module to the crate's
existing binary, such as `xtask/tests/integration/main.rs`, instead of a new top-level
file.

## Before Adding a Test

1. Name the behavior in one sentence and find its owner level from the list above.
1. Search for existing coverage with `rg` over test names and asserted values. If a test
   at that level already proves the behavior, extend it with a case instead of adding a
   function.
1. If a higher-level test already covers the behavior, add the lower-level test and
   narrow the higher one to what only it can observe.
1. Express variations as a case table in one test rather than near-identical functions.
1. Reuse the lightest existing fixture. When none fits, add a light builder to the
   suite's support module instead of reaching for a Git repository.

## Fixture and Time Rules

- Never initialize Git to test a transformation of in-memory state, and run Git commands
  directly only when Git behavior is the subject.
- Do not sleep on the wall clock to order events. Inject `Clock` or another time
  boundary; use `tokio::time::pause` where the code runs on Tokio time.
- Keep timeouts as failure guards only; a passing test must not wait for them. A passing
  test whose duration matches a timeout or interval, such as exactly 5 s, is waiting on
  a timer.
- Size large-input fixtures through injected limits instead of real megabytes. Coverage
  instrumentation multiplies per-byte work: an 8 MB input took ≈0.3 s locally and ≈18 s
  under coverage.
- In PTY scenarios, wait on content with `wait_for_text` or `eventually`, which return
  once the condition holds. `wait_for_stable_frame` always costs at least its
  `stable_ms`; reserve it for captured frames. `viewing_pause_ms` affects only VHS
  recordings, not PTY runs.
- Do not depend on host paths, users, or Git configuration; canonicalize expected paths
  and pin Git settings in fixtures.

## Consolidating Existing Tests

Consolidation removes duplicated proof, not failing evidence. It never replaces the root
rule against skipping or deleting a failing test during repair.

1. Pick a behavior cluster and list every test asserting it, across all levels.
1. Keep the lowest test that proves each distinct outcome; merge siblings into case
   tables; narrow higher-level tests to their unique assertions.
1. Delete a test only when another test at the same or a lower level asserts the same
   outcome. Name the superseding test in the change description.
1. Before deleting, confirm the superseding test reaches the same production lines; the
   `coverage` gate in CI must still pass.

## Slow Tests

Review the fixture of any level-1 or level-2 test that takes over ≈100 ms locally. When
`check-slow-tests` fails on a new test, fix the test rather than adding it to
`.config/slow-tests.yaml`. `skills/validate-changes/references/test-timings.md` has the
command that ranks tests by duration.
