# Documentation Content

Keep this subtree focused on current user behavior and durable architecture. Do not use
it as a changelog, implementation inventory, or agent-environment setup guide.

## Writing

- Keep every user-facing page concise, task-oriented, and written in plain language.
  Include only what readers need to understand, use, or troubleshoot the feature;
  preserve necessary prerequisites, limitations, and recovery steps. A page covers one
  task: when a section outgrows it, move the section to its own page with a navigation
  entry, link to it, and repoint every link to its old anchors. The site publishes
  `main` on every push, so a page describes what `main` does, with no version history,
  plan, or "not yet" wording. The notice on every documentation page says so and names
  the latest release: never write that a release has an option it lacks.
- Give each topic one canonical explanation and link to it instead of repeating it. Keep
  overviews to concepts and first steps, and keybinding tables to keys and actions.
- Keep contributor and architecture pages focused on durable concepts, boundaries, and
  guarantees. Leave implementation inventories and exhaustive test cases in source and
  tests; clearly distinguish proposed designs from shipped behavior.
- Preserve useful headings and anchors. Use short titled sections for prose and tables
  only for compact comparison data.
- Use checked Zola `@/...` links for internal Markdown targets; do not use relative
  `.md` or browser-relative links.
- Keep the clean-machine path executable: document Git and installation plus
  authentication of at least one supported agent CLI, or a ready harness model, before
  first launch.
- Keep provider prerequisites, authentication, invocation surfaces, and account caveats
  aligned among `README.md`, `getting-started/installation.md`, `agents/backends.md`,
  and, for harness providers, `harness/providers.md`. `README.md` is the concise public
  source of truth.
- Keep protocol and transport internals out of user pages unless users need them to
  operate Agentty.

## Sources of Truth

- Runtime mode handlers, visible tab labels, and
  `apps/agentty/src/presentation/help_action.rs` define shortcut names and availability.
  Document both directions of tab navigation.
- A table between `api-docs` markers is generated from its committed schema or its
  crate's Rust source, and a number followed by `<!--=Name-->` is bound to a Rust
  constant; change the source and regenerate them as
  `project/managing-docs-with-zola.md` describes. On a page with `api_reference = true`,
  give every prose mention of a number a readable Rust constant owns its marker;
  elsewhere, and for a number no marker can bind, link to the page that owns it instead
  of repeating it.

## Change Routing

- Use `getting-started/overview.md` only for concepts and first-run flow.
- Update `agents/backends.md` for visible backend or model behavior and the model lists,
  and `agents/harness-agent.md` for the terminal app's `ag-harness` agent: its model
  list, stored keys, sandbox, caches, and turn behavior.
- Update the `harness/` pages for the harness and the router as tools of their own:
  `cli.md` for the command, `providers.md` for keys, endpoints, and local servers,
  `library.md` and `router.md` for the crates, `protocol.md` for `ag-harness serve`, and
  `design.md` for boundaries. Write them from the `ag-harness-cli`, `ag-harness`, and
  `ag-router` sources, link to the crates' guides for the full contract, and never
  describe the terminal app there.
- Update the `sync/` pages for Sync's model, MCP tools and prompts, stores, search,
  tokens, or settings: `configuration.md` for each `sync-server` flag and variable,
  `administration.md` for operator commands, and `mcp.md` for tools. Write them from the
  `ag-sync`, `ag-sync-types`, and `sync-server` sources, and keep only what a
  self-hosted operator or agent uses.
- Update the `vision/` pages for Vision's action, review program, models, limits, or
  what a review reads and posts: `setup.md` for the workflow, token, approvals, skips,
  and check, `models.md` for providers and the notice, `limits.md` for limits and spend,
  and `configuration.md` for each action input and `agentty-vision review` setting.
  Write them from `actions/vision/action.yml` and the `agentty-vision` and `ag-vision`
  sources, and keep only what someone running Vision on their repository uses.
- Update `testty/`, `ag-usage/`, and `ag-release/` when that tool's install step, first
  example, or summary changes. Each stays one short page that links to the package's own
  document for the rest.
- Update the `project/` pages for what concerns more than one tool: `installation.md`
  for how each tool is installed and released, `packages.md` for package ownership, and
  `hosted-platform.md` for the platform. When a tool gets its first release, also update
  the table in `project/_index.md`.
- Update `usage/workflow.md` for session lifecycle, `usage/graph-proposals.md` for
  graphs, their worktrees and pull requests, and `usage/keybindings.md` for UI flow and
  controls. Update `usage/agent-definitions.md` for agent definition files,
  `usage/updates.md` for updating and restarting, and `usage/telemetry.md` for what is
  sent or exported.
- Update `architecture/runtime-flow.md` only for a new channel, owner, or ordering or
  recovery guarantee; what a component does goes on its component page.
- Keep forge documentation aligned with every supported forge family and CLI.
- When a product surface is removed, remove its navigation entry with its page.
