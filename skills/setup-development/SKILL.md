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

   `mise install` is the one supported way to get the tools `mise.toml` pins, at the
   versions and checksums `mise.lock` records. Run it after the Rust step: mise builds
   `cargo-public-api` with the toolchain's Cargo. Do not install these tools by another
   route; a second copy on `PATH` shadows the pinned one.

   Hooks take these tools from `PATH` and pin no version of their own, so run hooks from
   a shell where mise is activated or through `mise exec -- prek run`. `prek` installs
   the hook tools `mise.toml` does not pin, such as `mdformat`, from pins in
   `.pre-commit-config.yaml`; `rustfmt` and Clippy come from Rustup.

   `prek install -f` installs the fast `pre-commit` checks; CI runs the full validation
   gates.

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

- **Coverage:** the coverage hook also runs the native `ag-harness` sandbox
  qualification, which fails closed without enforcement: Linux hosts need Bubblewrap at
  `/usr/bin/bwrap` with unprivileged user namespaces, as CI provisions in
  `.github/actions/setup-native-sandbox/action.yml`. CI installs its tools with
  `mise install` from `mise.toml`, as `.github/actions/setup-rust-prek/action.yml` does,
  so a local `mise install` reproduces them.

- **`ag-release` tests:** its npm package tests install and run the package with Node.js
  18 or newer and `npm`, which GitHub-hosted runners provide.

- **Timing collector:** changes under `.github/actions/test-timing/` or to the hook
  catalog also run `test-timing-action` on Bun. In CI, the JavaScript action itself runs
  on the runner's Node.js 24, also inside E2E jobs. This is a repository tooling
  requirement, not an application runtime dependency.

- **Vision smoke fakes:** changes under `.github/vision-smoke/` or to the hook catalog
  run `test-vision-smoke-fakes` on Bun, which also needs `openssl`. In CI, the
  `Agentty Vision action` job serves the fakes with the runner's Node.js.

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

Worktrees keep separate `target/` directories and share compiled crates through
`sccache`, which Cargo reaches through `.cargo/rustc-wrapper.sh`, and which
`.cargo/cc-wrapper.sh` also gives the C and assembly compiles of native build scripts,
such as `aws-lc-sys`'s, as `HOST_CC`. A fresh worktree takes its dependencies, unchanged
workspace crates, and those C objects from the cache and compiles only what `sccache`
never stores: procedural macros, build scripts, and linked binaries. The comments in the
wrappers and in `.cargo/compiler-cache.toml` say when a result is reusable from another
checkout.

- Keep the wrappers enabled for routine and agent sessions; set `RUSTC_WRAPPER=` and
  `HOST_CC=cc` only to diagnose the cache itself.
- Leave `SCCACHE_BASEDIRS` to `.cargo/rustc-wrapper.sh`, which registers each checkout
  itself.
- Set the cache location or size in the `sccache` configuration file, not in one
  session's `SCCACHE_DIR` or `SCCACHE_CACHE_SIZE`: any checkout's wrapper can restart
  the server, which then runs with that session's environment. The 10 GiB default fills
  up and parallel worktrees on different commits evict each other's results, so set
  `size = 42949672960` (40 GiB) under `[cache.disk]` in
  `~/Library/Application Support/Mozilla.sccache/config` (Linux:
  `~/.config/sccache/config`), with the user's approval. A server picks it up at its
  next restart; `sccache --show-stats --stats-format=json` reports it as
  `max_cache_size`.
- Run Cargo through `mise exec --` or a shell where mise is activated, which puts the
  pinned `sccache` ahead of any other on `PATH`. A server started outside it, such as a
  Homebrew one, keeps its version until a new checkout registers and restarts it;
  `.cargo/rustc-wrapper.sh` never restarts a server only because its version differs.
- A worktree inside another checkout, such as one under `.claude/worktrees/`, also loads
  that checkout's `.cargo/config.toml`, and Cargo joins both `rustflags` lists. Its
  compiler flags differ, so it shares results only with other worktrees nested the same
  way. The worktrees that `skills/manage-worktrees/SKILL.md` places all live there, so
  they share with one another.
- After upgrading `sccache`, or changing either wrapper or these settings, build
  identical sources from two checkout roots and confirm with `sccache --show-stats` that
  the second build reports cache hits and both roots as base directories.

Cargo and nextest default to one job or test per CPU. When several sessions build or
test at once, `skills/manage-worktrees/SKILL.md` gives the share of the cores that
`CARGO_BUILD_JOBS` and `NEXTEST_TEST_THREADS` take in each.

Coverage hooks build under the worktree's own `target/llvm-cov-target`, even when
`CARGO_TARGET_DIR` is set. To relocate that directory, set `CARGO_LLVM_COV_TARGET_DIR`
and keep it separate from the ordinary build directory.

## Handoff

Report the tools installed or found missing, their versions where a minimum applies, and
any hook still blocked by an unavailable tool or platform requirement.
