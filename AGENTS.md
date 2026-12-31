# Agentty

Agentty is a Rust workspace of open-source tools for agentic development: a terminal ADE
(Agentic Development Environment) and the crates and apps around it.

## Start Here

- Read this root guide and each ancestor `AGENTS.md` for the paths you will inspect or
  change. Nested guides add local rules; they do not replace inherited requirements.
  Load unrelated guides and skill references only when the task needs them.
- Read `skills/AGENTS.md` and use the smallest matching skill set when a request names a
  skill or clearly matches one.
- For external library, framework, SDK, API, CLI, or cloud-service details, query
  Context7 before answering or coding; fall back to official documentation only when
  Context7 is unavailable. Documentation lookup is permitted during inspection-only
  reviews; reuse already-fetched documentation when the version and question still
  match.
- On a non-`main` branch, inspect the complete diff from the fork point, including
  committed, uncommitted, and untracked changes, before deciding what changed.
- Before editing, identify affected tests, documentation, dependencies, dependents, and
  repository hooks.
- Follow `crates/AGENTS.md` for Rust conventions, including workspace dependency rules
  when editing the root `Cargo.toml`.
- Read `design/DESIGN.md` before changing how a web page or the terminal palette looks.
- Edit files with the harness's edit or patch tool, not ad hoc scripts such as Python
  heredocs. A mechanical change across files, such as a rename, may use `sed` or
  `ast-grep`; read the whole diff afterwards.

## Product vs Repository Scope

- Resolve scope from the request and conversation context. Requests to review or fix
  this checkout authorize that work without requiring an explicit repository name.
- Apply requirements about Agentty-managed projects to the product. Ask for
  clarification only when product versus checkout scope remains ambiguous and would
  change the action; continue independent work while awaiting the answer.

## Model Execution Boundary

Every Agentty-managed action requiring model reasoning or generation must follow **Run
Worker → Agent Runtime → Harness → LLM**, including background and utility work. This
applies to every harness. Application workflows must not invoke harnesses or model APIs
directly, including for retries or nested calls.

Follow
`docs/site/content/docs/core-components/execution-components/execution-boundary.md` for
the execution contract and `apps/agentty/src/app/AGENTS.md` for workflow integration
rules.

## Repository Layout

- `apps/*` hold binaries: each package there builds at least one binary, and every
  released app lives there.
- `crates/*` hold libraries: no package there is released as an app, depends on a
  package under `apps/`, or builds a binary other than a helper that only its own
  library starts and its manifest declares.
- Logic that more than one package uses belongs in a library under `crates/`; an app
  keeps only the logic that nothing else uses.
- Packages outside both directories, such as repository tooling, are not governed by
  this rule.
- A repository check can enforce the first two rules; review enforces the third.

## Non-Negotiable Gates

`standards.toml` exports the shared gates to downstream workspaces; the Agentty gates
apply only here.

### Shared Gates

- Preserve unrelated user changes.
- Use integration tests appropriate to the public surface for CLI, library, or backend
  features that no more specific gate covers.
- Every coverable line and function of production Rust code stays at 100% automated test
  coverage. Never add coverage ignore patterns or service-side exclusions to satisfy it.
- Prefer removing obsolete behavior within the requested scope. A removal takes
  everything only the removed behavior used: code, tests, configuration, writes of data
  nothing reads any more, and the documents and comments that describe it. It leaves no
  stub, no test that only asserts the behavior is gone, and no document line saying so,
  except a changelog entry. Ask only before deleting data already stored, or when
  choosing between preserving an existing public contract and making a breaking change
  that the user has not already authorized; leave unrelated compatibility behavior
  alone.
- Never silence a security finding to pass a check: ignoring an advisory or dismissing a
  code-scanning alert is a maintainer's decision. Fix the code, or stop and ask.

### Agentty Gates

- Agentty UI features demonstrable in a PTY scenario require `FeatureTest` E2E coverage
  under `apps/agentty/tests/e2e/`; follow `apps/agentty/tests/e2e/AGENTS.md`. For
  behavior requiring live backends or unavailable infrastructure, report the exact
  coverage gap and test the supported boundaries deterministically.
- When changes affect published feature captures or recording settings, use
  `skills/refresh-feature-recordings/SKILL.md`. Refresh each affected GIF, hash sidecar,
  and PNG poster together; passing behavioral assertions alone does not establish
  artifact freshness.
- A change to an instruction that prompt-evaluation cases cover lands on its scripted
  cases, the deterministic tests and graders, and a current
  `evaluations/inventory.toml`. Never call an external model API to validate it. A live
  run is optional and only against a local model, as `skills/evaluate-prompts/SKILL.md`
  describes.

## Quality Gates

`.pre-commit-config.yaml` owns hook IDs and executable definitions. Invoke checks
through `prek`. Focused E2E and container recording commands in
`skills/write-feature-tests/` and `skills/refresh-feature-recordings/` are explicit
exceptions; keep those commands there.

- Follow the required iteration, handoff, and failure-diagnosis procedure in
  `skills/validate-changes/SKILL.md`; use `skills/setup-development/SKILL.md` for setup.
  Format touched paths before focused tests. Final validation covers every touched file,
  changed package, affected dependent, and public contract. Unchanged dependencies need
  no retest.
- Pull-request CI owns fresh `coverage` (including the `test-workspace` selection) and
  full `test-agentty-e2e`. Run these locally only to diagnose their CI failure or when
  requested; also run `test-workspace` when impact cannot be bounded. Diagnose the
  single failing hook.
- Run hooks in the inherited environment. Do not override `CARGO_HOME`, `PREK_HOME`,
  `RUSTC_WRAPPER`, `TMPDIR`, or `CARGO_TARGET_DIR`, or copy registries, toolchains, or
  caches into the worktree: the final validation refuses a build directory outside the
  checkout; a check in one shared between worktrees can run another branch's build as if
  it were fresh; and worktrees share compilations only through the compiler cache that
  `skills/setup-development/SKILL.md` describes. Report environment failures instead of
  building a replacement environment.
- Render browser screenshots through Playwright, Puppeteer, or `chrome-headless-shell`.
  Launch a full Chrome or Chromium binary directly only with `--use-mock-keychain` and
  `--password-store=basic`; otherwise each macOS launch requests the user's login
  keychain password.
- Before container work, read
  `skills/refresh-feature-recordings/references/recording.md`. Use only cataloged hooks
  and the commands in that file and `skills/maintain-e2e-image/SKILL.md`; do not compose
  ad hoc container invocations, images, or wrappers.

## Documentation

Apply the smallest documentation update matching the change:

- Keep documentation short and conceptual unless detailed implementation documentation
  is explicitly requested.
- Keep Rust doc comments current for touched public APIs and related elements.
- Update `docs/site/content/docs/` for user-visible behavior; route architecture changes
  using the canonical references below.
- Keep the root `README.md` concise. Update it only for public prerequisites, usage,
  features, or crate information a new reader needs, in a sentence or short bullet. Put
  the details in `docs/site/content/docs/` and link to them instead of repeating them.
- Update `CHANGELOG.md` for shipped behavior during release work.
- In prose, wrap code identifiers, file names, key bindings, and configuration literals
  in backticks.

Follow the nearest documentation guide for exact routing and integrity rules.

## Git and Releases

- The repository is public. Keep commit messages, PR descriptions, and review comments
  free of sensitive information: secrets, credentials, personal data such as names,
  emails, or usernames, home-directory paths, private or session links, the names, task
  numbers, and links of a private tracker or repository, and details about individual
  users from telemetry. Describe affected users by role, and the need behind a change as
  that of a user, an embedder, or a self-hosting operator: never name a private consumer
  of this code or describe how one is built.
- An agent merges a pull request only when its task includes merging it, with a plain
  `gh pr merge <pull request>`, or for a stack the command
  `skills/deliver-changes/SKILL.md` gives, and only once every required check succeeded
  on the head commit, with none pending or missing, and no requested changes or
  unresolved review threads remain. Never pass `--admin` or bypass a requirement another
  way. Fix or answer each review thread, an automated reviewer's included, then resolve
  it. `main` requires no approval, so when a green pull request still cannot merge, look
  first for an unresolved thread or an open code-scanning or code-quality finding: fix
  the finding, never dismiss it.
- A release starts only when a maintainer asks for that release; one request covers one
  release. Use `skills/bump-version/SKILL.md` to prepare it: local work stops at the
  ordinary version-bump change, and no release tag is created or published locally.
- After that change lands, create its `v`-prefixed tag for the exact commit in the
  GitHub UI; the release workflows publish from that tag, once a maintainer approves
  them in the `release` environment as the skill describes.
- `.github/workflows/release.yml` drives releases through `ag-release`
  (`apps/ag-release`), which generates it. Never edit it by hand: change
  `[workspace.metadata.release]` or that package and regenerate it with
  `cargo run -p ag-release -- workflow`. Its `plan` job is a required check on `main`,
  so it must keep that name and keep running on every pull request and merge-queue
  check.

## Standalone Harnesses

When you, or a harness such as Claude Code or Codex, run checks, Git, pull request, or
review steps directly in a checkout, read and follow `skills/deliver-changes/SKILL.md`
first, and `skills/manage-worktrees/SKILL.md` before creating, building in, or removing
a worktree; Agentty sessions skip both. Agentty keeps its own session worktrees under
`~/.agentty/wt` on `wt/` branches: never create, change, or remove one. The worktree
collector here is `cargo run -q --locked -p xtask -- worktree-gc`, with `--dry-run`,
`--build-output` while free disk is below the budget, and `--offline`, which skips
asking GitHub whether a branch's pull request merged.

A standalone harness with a connected Sync MCP server
(`docs/site/content/docs/sync/mcp.md`) reads its project context before changing code
and follows its instructions and tool answers. A private Sync server is a private
tracker under the first bullet of "Git and Releases".

## Instruction Files

### Writing Instructions

- Add or change an `AGENTS.md` only for durable scope-specific purpose, invariants,
  change routing, or documentation synchronization. A feature change adds a line only
  for one of these, never to describe what a page, route, migration, or worker does:
  that belongs in its documentation or doc comment.
- Do not duplicate inherited rules, implementation inventories, or facts readily
  recoverable from manifests, module routers, tests, or CLI help.
- State what is true now: no history, no plans, and no wording for a past or future
  state, such as "former", "not yet", or "once it exists".
- Do not restate a rule that Clippy or a repository hook already enforces.

### Instruction Checks

- The `check-instructions` hook checks literal repository paths, local Markdown links,
  parent-relative paths in `AGENTS.md`, instruction aliases, and hook names in
  `prek run` examples. Keep its regression tests aligned when changing the instruction
  format.
- `standards.toml` exports instruction sections by heading. Put workspace-specific
  guidance in a section it does not export; the `check-standards` hook rejects exported
  text that names this workspace's crates, hooks, or unexported paths.

## Canonical References

Update these architecture pages when their subject changes; keep file-level detail in
source routers and doc comments:

- `docs/site/content/docs/project/packages.md`: package ownership.
- `docs/site/content/docs/architecture/application-layers.md`: the ADE's crates and
  layer boundaries.
- `docs/site/content/docs/architecture/runtime-flow.md`: orchestration and channels.
- `docs/site/content/docs/project/testability-boundaries.md`: external boundaries, with
  the ADE's in `docs/site/content/docs/architecture/application-boundaries.md`.
- `docs/site/content/docs/architecture/change-recipes.md`: contributor change paths.
