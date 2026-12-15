# Workspace Crates

`crates/` contains the library members of the Rust workspace and `apps/` the binaries;
the conventions below apply to both. Treat manifests and module roots as the source of
truth for the member and module inventory.

## Rust Conventions

### Workspace and Modules

- Member manifests inherit shared package metadata with `workspace = true`.
- Use singular Rust file names.

### Readability

- Order code for top-to-bottom reading: public before restricted before private, with
  callees ordered by first use.
- Prefer module-oriented internal imports, use direct item imports only when clearer,
  and do not mix imported-module and fully qualified styles.
- Add `new()` or `Default` only for meaningful initialization. Prefer associated
  constructors over free construction helpers.
- Put an inherent `impl` directly below its struct and trait implementations after it.
  Keep helpers used by one type inside that type's `impl`.
- Alphabetize struct fields within each visibility group.
- Use descriptive names; avoid near-identical names in one scope.
- Separate logical blocks with blank lines, including before explicit or implicit
  returns except in a one-expression block.
- Introduce abstractions only for reuse, reduced complexity, or testability. Inline
  pass-through wrappers that add no behavior or boundary.

### Tests and Boundaries

- In `*_test.rs` files, import through `crate::` paths to the owning production module,
  or through named `super::` imports for private items in the parent module. Import
  sibling fixtures through their support module. Test-module routers declare child
  modules; each child imports its own dependencies instead of relying on imports
  forwarded through the router. Preserve production visibility when importing private
  internals.
- Split large `*_test.rs` suites by behavior behind a test-module router; keep access to
  private internals through child modules rather than widening production visibility.
- Do not vary production fields, trait contracts, defaults, or control flow for tests,
  including behind `test-utils`; inject dependencies instead. Feature-gated shared mocks
  are the exception.
- Keep suite-local fixtures with their tests, crate-wide fixtures in test-gated support
  modules, and cross-crate support behind `test-utils`. Put public-contract integration
  tests in each crate's `tests/` and shared integration helpers in `tests/support/`.
  Each file directly under `tests/` links its own binary, so add a plain suite as a
  module of the crate's `tests/integration/main.rs` unless it needs its own target, such
  as a different feature set or harness.
- Keep coverage filename filters aligned with the test-file convention when moving
  suites; preserve coverage of production code.
- Keep a real test for an isolated external command. For flows with multiple external
  calls, inject a trait boundary and use deterministic mocks.
- Reuse named fixtures, builders, and expectation helpers instead of duplicating test
  setup. Do not expose production APIs solely to share test fixtures.
- Route process, filesystem, network, terminal, and time access through injected
  boundaries in orchestration code.
- When removing behavior, test the remaining supported path.

### Workspace Test Routing

- Choose each test's level and fixture with `skills/test-pyramid/SKILL.md`; the Tests
  and Boundaries rules above govern how test files are written.
- Put Agentty PTY workflows in `apps/agentty/tests/e2e/`.

## Tokio

- Enable only required Tokio features.
- Use `tokio::process::Command` for streamed subprocesses and
  `tokio::task::spawn_blocking` for blocking synchronous work.
- Prefer variable shadowing or a scoped block when cloning values into spawned `move`
  closures.

### Mutex Selection

- Default to `std::sync::Mutex`; use `tokio::sync::Mutex` only when the protected
  critical section itself awaits.
- Never hold an async mutex merely to perform synchronous work such as writing to a
  `std::fs::File`.
