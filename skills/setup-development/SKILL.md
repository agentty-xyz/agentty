---
name: setup-development
description: Prepare an Agentty checkout for development, install the toolchain and check runner, configure the shared build cache and parallelism, and reproduce CI tooling.
---

# Set Up Development

Use this skill when preparing a fresh checkout or worktree, when a hook fails because a
tool is missing, or when reproducing CI tooling. `README.md` documents public runtime
prerequisites and backend authentication; this skill covers contributor tooling only.

## Install the Toolchain

1. Install Rust through Rustup with the toolchain pinned in `rust-toolchain.toml`, plus
   the formatter, linter, and coverage components:

   ```sh
   rustup toolchain install --profile minimal --no-self-update
   rustup component add clippy rustfmt llvm-tools-preview
   ```

1. Install [mise](https://mise.jdx.dev/getting-started.html) and
   [activate it in your shell](https://mise.jdx.dev/getting-started.html#activate-mise),
   then install every other contributor tool from the root `mise.toml`:

   ```sh
   mise install
   prek install -f
   ```

   `mise install` is the one supported way to get `prek`, `uv`, Bun, `ast-grep`,
   `cargo-nextest`, `cargo-llvm-cov`, `cargo-audit`, `cargo-machete`,
   `cargo-semver-checks`, `cargo-public-api`, Zola, and `sccache`. It installs only the
   versions and checksums `mise.lock` records for Linux and macOS on x64 and arm64. Run
   it after the Rust step: `cargo-public-api` publishes no binary, so mise builds it
   with the toolchain's Cargo, and the lock holds no checksum for it. Do not install
   these tools by another route; a second copy on `PATH` shadows the pinned one.

   Hooks run these tools as system tools from `PATH` and pin no version of their own:
   `ast-grep` and `ast-grep-test` use `ast-grep`, the Bun and Zola hooks use `bun` and
   `zola`, `validate-prek-config` uses `prek`, the nextest and coverage hooks use
   `cargo-nextest` and `cargo-llvm-cov`, and the Cargo-subcommand hooks use
   `cargo-audit`, `cargo-machete`, `cargo-semver-checks`, and `cargo-public-api`. Run
   them from a shell where mise is activated or through `mise exec -- prek run`. Hooks
   whose tool `mise.toml` does not pin, such as `mdformat`, `djlint-reformat`, and the
   `pre-commit-hooks` checks, are installed by `prek` from pins in
   `.pre-commit-config.yaml`; `rustfmt` and Clippy come from Rustup.

   `prek install -f` installs the fast `pre-commit` checks; CI runs the full validation
   gates. `.config/nextest.toml` requires `cargo-nextest` 0.9.115 or newer, so the local
   profile inherits CI's resource limits and timeouts.

1. Launch the application from the workspace with `cargo run -p agentty --bin agentty`.

## Changing a Tool Version

Renovate proposes the routine updates (see "Automated Updates" below). To change a tool
by hand, edit the version in `mise.toml`, then run `mise lock` to record its checksums
for every platform, and commit both files; `mise lock --check` reports a `mise.lock`
that no longer matches `mise.toml`. `lockfile_platforms` in `mise.toml` names the
platforms `mise.lock` covers. Exact pins skip mise's seven-day release age rule, so
confirm that a new release is at least a week old. CI installs its tools from the same
two files, so nothing else changes for them; `.pre-commit-config.yaml` pins only the
tools its hooks install themselves and `mise.toml` does not. The
`no-tool-install-outside-mise` ast-grep rule fails the `ast-grep` hook, locally and in
CI, when a workflow, composite action, or hook installs a tool `mise.toml` pins through
a setup action, `cargo install`, `uv tool install`, a package manager, or a download, or
pins its wheel in `additional_dependencies`; when `mise.toml` pins another tool, add it
to the rule's lists. The `mise` binary CI runs is pinned separately, by the `version`
input of the `jdx/mise-action` steps in `.github/actions/setup-rust-prek/action.yml` and
`.github/workflows/pages.yml`; the action verifies the release it downloads, so the pin
needs no checksum. If mise reports that it is older than `min_version`, run
`mise self-update` or upgrade it with your package manager; raise `min_version` only
when a newer mise feature is needed. Rust stays on Rustup and `rust-toolchain.toml`;
mise does not manage it.

## Automated Updates

Renovate, configured in `.github/renovate.json5`, opens grouped pull requests on Mondays
for the Cargo workspace, GitHub Actions, the hook catalog in `.pre-commit-config.yaml`,
the pinned nightly in `rust-toolchain.toml`, the tools in `mise.toml` (with `mise.lock`
for every locked platform), and the `mise` version in the `jdx/mise-action` steps. A
release must be seven days old first; security fixes skip the schedule and the wait, as
long as the repository keeps Dependabot alerts enabled. The nightly moves with
`cargo-semver-checks` and `cargo-public-api` in one pull request, because a release of
either supports a range of rustdoc JSON formats. Renovate does not touch
`container/e2e.Containerfile` (its pins carry checksums and the recorded GIF hashes
depend on them, so a maintainer moves them as `skills/maintain-e2e-image/SKILL.md`
describes), the E2E image digest in `.github/workflows/e2e.yml`, the runner images, or
the Node.js versions in the generated release workflow. The `renovate-config-validator`
hook checks the file; run it with
`mise exec -- prek run renovate-config-validator --files .github/renovate.json5`.

## Tooling for Specific Hooks

- **Coverage:** the coverage hook needs both Cargo subcommands. It also runs the native
  `ag-harness` sandbox qualification, which fails closed without enforcement: Linux
  hosts need Bubblewrap at `/usr/bin/bwrap` with unprivileged user namespaces, as CI
  provisions in `.github/actions/setup-native-sandbox/action.yml`. CI installs its tools
  with `mise install` from `mise.toml`, as `.github/actions/setup-rust-prek/action.yml`
  does, so a local `mise install` reproduces them.

- **Database tests:** tests that need Postgres, such as the pgvector smoke test in
  `crates/ag-sqlite/tests/`, connect to a throwaway server and fail without one; they
  never skip. It needs Podman or Docker. Start it before `test-workspace`, `coverage`,
  or a focused run of those tests, and stop it when done:

  ```sh
  prek run test-db-start --hook-stage manual
  prek run test-db-stop --hook-stage manual
  ```

  The server runs Postgres 17 with pgvector 0.8.0 from the image digest pinned in
  `container/test-db.sh`, on `127.0.0.1:54330` with its data in memory, so stopping it
  removes every database. Tests read the address from `AGENTTY_TEST_DATABASE_URL` and
  default to `postgres://postgres:postgres@127.0.0.1:54330/postgres`; set the variable
  to use another server. CI starts the same server with `container/test-db.sh start`
  before the coverage and full-suite steps.

- **Published-crate checks:** the `cargo-semver-checks` hook needs the `mise.toml` pin;
  a newer nightly can require a newer release to read its rustdoc JSON.

- **Public API snapshots:** the `public-api` hook needs the `cargo-public-api` pin in
  `mise.toml`, which moves together with the nightly the same way.

- **`xtask release` tests:** its npm package tests install and run the package with
  Node.js 18 or newer and `npm`, which GitHub-hosted runners provide.

- **Timing collector:** changes under `.github/actions/test-timing/` or to the hook
  catalog also run `test-timing-action` on Bun. In CI, the JavaScript action itself runs
  on the runner's Node.js 24, also inside E2E jobs. This is a repository tooling
  requirement, not an application runtime dependency.

- **Website:** the `zola-check` hook and the preview of `docs/site/` use the Zola that
  `mise install` provides:

  ```sh
  zola --root docs/site serve
  ```

  The local preview uses the production PostHog project from `docs/site/config.toml`, so
  local visits send real events; exclude them in PostHog by filtering on `$host`.
  Session replay starts only after allowing analytics and requires Session Replay to be
  enabled in the PostHog project's settings.

- **Design gallery:** changes to `design/` or the docs site's styles, templates, or
  scripts run the `design-gallery` hook, which needs Zola, Bun, and a Chromium-based
  browser: Google Chrome or Chromium in its usual install path, a headless shell that
  Playwright installed, or any of them named by `CHROME_PATH`. Changes to the gallery
  check itself run `design-gallery-check-test` on Bun. GitHub-hosted runners provide
  Chrome, and the workflows install Zola and Bun with `mise`. Locally, `mise install`
  provides both.

- **Feature recording:** intentional recording also needs a running Podman environment;
  follow `skills/refresh-feature-recordings/references/recording.md` for the canonical
  container workflow.

## Build Cache and Parallelism

`mise install` provides `sccache` 0.20.1 or newer, which shares compiled crates across
worktrees. The Cargo wrapper, `.cargo/rustc-wrapper.sh`, uses `sccache` when its server
is available and otherwise invokes the compiler directly. It also retries directly when
`sccache` returns status `254`, such as when its server retains a deleted temporary
directory, and preserves other exit statuses. Keep the wrapper enabled for routine and
agent sessions; set `RUSTC_WRAPPER=` only to diagnose the cache itself.

Worktrees keep separate `target/` directories and share compilations through the cache.
A fresh worktree takes its dependencies and unchanged workspace crates from it and
compiles only what `sccache` never stores: procedural macros, build scripts, and linked
binaries. Three parts make a result reusable from another checkout root:

- **Registered roots:** the `sccache` server shares results between the checkout roots
  it listed as base directories when it started. The first compilation in a checkout
  restarts the server to add its root and keeps the listed roots that still exist;
  builds running elsewhere continue. A session that cannot write the cache directory,
  such as a sandboxed one, leaves the server alone and uses the cache without sharing
  its workspace crates. Leave `SCCACHE_BASEDIRS` to the wrapper: a root listed by hand
  also shares builds from a checkout whose wrapper lacks the next rule.
- **Relative source paths:** the `dev` profile's `trim-paths` settings in
  `.cargo/config.toml` record workspace sources relative to the root, and the wrapper
  sends a workspace crate through the cache only then. Builds that keep absolute paths
  compile workspace crates directly: the coverage hooks, which set
  `CARGO_PROFILE_DEV_TRIM_PATHS=none`, and the `debugging`, `release`, and `dist`
  profiles. A Cargo older than 1.101 accepts those settings only with
  `CARGO_UNSTABLE_TRIM_PATHS=true`, which the E2E container commands set for the image's
  pinned nightly.
- **Cached workspace crates:** Cargo still compiles workspace crates incrementally, and
  the wrapper lets `sccache` store the results. After a cache hit, the first edit of
  that crate compiles it once without incremental state. While its server runs,
  `sccache` reuses the list of files it found a crate reads, and a new file that only a
  macro reads, such as a migration for `sqlx::migrate!`, does not appear on it. The
  wrapper therefore passes a digest of the crate's file names, so that adding or
  removing a file makes `sccache` list the crate again.

An older `sccache` keeps working, but it stores no workspace crates and shares no result
that depends on the checkout path. The wrapper registers checkouts only with 0.20 or
newer, because earlier servers report base directories without applying them to Rust.
Two limits remain with a current one:

- A worktree inside another checkout, such as one under `.claude/worktrees/`, also loads
  that checkout's `.cargo/config.toml`, and Cargo joins both `rustflags` lists. Its
  compiler flags differ, so it shares results only with other worktrees nested the same
  way. It also inherits the outer checkout's `trim-paths` settings: a nested branch that
  predates them writes relative paths in coverage reports, and one pinned to a nightly
  older than 2026-10-19 builds only with `CARGO_UNSTABLE_TRIM_PATHS=true`.
- Any checkout's wrapper can restart the server, which then runs with that session's
  environment. Set the cache location or size in the `sccache` configuration file, not
  in one session's `SCCACHE_DIR` or `SCCACHE_CACHE_SIZE`.

After upgrading `sccache`, or changing these settings or the wrapper, build identical
sources from two checkout roots and confirm with `sccache --show-stats` that the second
build reports cache hits and both roots as base directories.

Cargo uses its CPU-based job default. When running several sessions, set
`CARGO_BUILD_JOBS=2` (or another suitable budget) in each session's environment.

Coverage hooks use `target/llvm-cov-target`, separate from ordinary builds, even when
`CARGO_TARGET_DIR` is set; this makes `cargo-llvm-cov`'s default isolation explicit.
Override `CARGO_LLVM_COV_TARGET_DIR` to relocate coverage artifacts, keeping it separate
from the ordinary build directory. Each coverage hook pools its raw `.profraw` profiles
into a few files per test binary and deletes them when it exits; the report it wrote is
what later steps read.

## Handoff

Report the tools installed or found missing, their versions where a minimum applies, and
any hook still blocked by an unavailable tool or platform requirement.
