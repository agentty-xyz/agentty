# Instruction and Hook Maintenance

## Instruction Checks

`check-instructions` validates instruction aliases, literal repository paths, local
Markdown link targets, and hook IDs used in `prek run` commands across `AGENTS.md`
files, `CONTRIBUTING.md`, and every Markdown file under `skills/`, and rejects
parent-relative paths in `AGENTS.md` files. It runs through `xtask check-instructions`
on every default check invocation, including when referenced files are moved or deleted.
The check lives in `crates/ag-instruction`, which a downstream workspace can call;
`xtask` holds this repository's configuration. Its unit and public CLI tests cover valid
and broken instruction fixtures; validate checker changes with the affected-package
recipe in `skills/validate-changes/SKILL.md` for `xtask` and `ag-instruction`, whose
suites the coverage gate includes.

`check-inventory` compares `evaluations/inventory.toml` with the guides, skills, agent
definitions, and templates of the checkout, and rejects a note to a model written inline
in Rust. It runs on every default check invocation; `skills/evaluate-prompts/SKILL.md`
says how to fix what it reports.

## Test and Coverage Hooks

`xtask/tests/integration/test_focused.rs` and `xtask/tests/integration/coverage_hook.rs`
execute the cataloged `test-focused`, `coverage`, and `coverage-focused` commands with a
stub runner to verify selection, required inputs, arguments, stale-report removal,
isolation of coverage build settings from `check-coverage`, and failure propagation.
`xtask/tests/integration/harness_feature_hooks.rs` checks that
`clippy-ag-harness-features` and `coverage-ag-harness-features` build every selection
without default features under selected feature unification, keep it and the coverage
build settings away from `check-coverage`, and propagate failures.
`xtask/tests/integration/coverage_hook.rs` also checks that all four coverage hooks pool
their raw profiles, delete them after passing and failing runs, and build with absolute
source paths. `check-slow-tests` starts the workspace build of `coverage` again to time
a test a second time; `xtask/tests/integration/slow_test_hook.rs` compares the settings
and arguments of the two, since any difference would rebuild the workspace.

The coverage hooks set `CARGO_PROFILE_DEV_TRIM_PATHS=none`, so reports name sources by
absolute path and `.cargo/rustc-wrapper.sh` keeps those workspace builds out of the
compiler cache that worktrees share. `xtask/tests/integration/rustc_wrapper.rs` runs the
wrapper with a stub cache and compiler to verify that rule, registration of the checkout
with the cache server, and failure fallbacks.

The coverage hooks set `LLVM_PROFILE_FILE_NAME` to a name with a `%9m` merge pool and no
`%p`, so the test processes of one binary merge their counters into at most nine files.
`cargo-llvm-cov`'s default name adds the process ID: every one of the roughly 10,000
nextest processes then writes its own profile, gigabytes in total, and the report has to
merge them all. A test that hands a child process its own profile derives the name from
the inherited `LLVM_PROFILE_FILE`, keeping the `.profraw` extension and the directory.

`coverage-ag-harness-sandbox` has no other regression coverage; configuration and
instruction checks are not replacements. Review changes to coverage commands, compiler
wrappers, and native sandbox setup for argument quoting, failure propagation, report
freshness, and setup ordering.
