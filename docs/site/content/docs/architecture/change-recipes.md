+++
title = "Change Recipes"
description = "Concrete change paths for common contribution scenarios, plus a contributor checklist."
weight = 4
+++

<a id="architecture-change-recipes-introduction"></a> Use these recipes to route changes
through the correct modules without crossing layer boundaries. Module routers and doc
comments identify the exact files.

<!-- more -->

## Add or Modify a Session Workflow

1. Keep frontend-neutral request/result models and programmatic operations in
   `ag-session`.
1. Update Agentty orchestration in `apps/agentty/src/app/session/` and adapt it through
   `apps/agentty/src/app/session_api.rs`.
1. Route background-callable operations through the bounded actor in
   `apps/agentty/src/app/session_runtime.rs`; do not share `App` behind an async mutex.
1. Keep persistence in `ag-store` domain modules and Git operations behind `GitClient`.
1. Preserve the session-branch invariant: an unpublished branch holds one evolving
   commit, created by the first file-changing turn and amended by later ones; a
   published branch gains one commit per file-changing turn instead.
1. Update `docs/site/content/docs/usage/workflow.md` when lifecycle or status behavior
   changes.

## Add an Agent Definition

Add a repository definition under `.agents/agents/<id>/agent.md`, or a bundled
definition under `crates/ag-session/src/agents/`. Both use the same parser. Keep host
workflow contracts separate from definition identity and preserve task snapshots when
changing admission or continuation.

## Define a Generic Execution Graph

Follow the
[execution graph contracts](@/docs/core-components/durable-components/execution-graph.md)
and their [design reasons](@/docs/architecture/execution-graphs.md). Keep model-authored
proposals in `ag-protocol`, pure graph shapes and resolution in `ag-session`, durable
snapshots, results, and atomic admission in `ag-store`, and dispatch in the `ag-worker`
`GraphExecutor`. Inject worker adapters through `GraphNodeRunner`, place nodes in their
Envs through `GraphEnvResolver`, and share `GraphResources` Env leases with other host
work. Test structural rules without storage or workers, storage invariants with SQLite,
and dispatch through the public API.

## Add a New Agent Backend or Model

1. Declare model IDs, descriptions, provider order, speed support, and known context
   budgets together in the `ag-session` model catalog. Keep provider defaults and
   retired-ID mappings explicit; removing a public enum variant is a Rust API change.
1. For a new backend, add behavior in `crates/ag-agent/src/agent/` and register it in
   the provider registry. Backends consume catalog capabilities instead of keeping their
   own model lists.
1. Keep transport selection, parsing, streaming, and provider setup in `ag-agent`;
   application workflows continue through worker clients.
1. Update `docs/site/content/docs/agents/backends.md`.

## Add a Built-in `ag-router` Model

1. Add the model's wire capabilities and reasoning mapping to its `ProviderSpec` preset
   in `crates/ag-router/src/preset.rs`. A provider that needs no new wire behavior needs
   no code: hosts describe it with a `ProviderSpec`.
1. Add local HTTP tests for schema format, capabilities, reasoning fields, and error
   mapping, and a golden request to the protocol's conformance suite under
   `crates/ag-router/tests/`.
1. Expose it through `ag-harness` configuration only if the harness supports its
   capabilities.
1. To offer it under `ag-harness` in Agentty's `/model`, add it to the `Harness` entries
   of the `ag-session` model catalog. `ag-agent` registers it from its `ag-harness`
   `ModelSpec`; declare a `ModelProfile` in `ag-agent` only when that specification has
   none.

## Add or Change a Utility Agent Prompt

1. Submit an owned `OneShotRequest` through the worker `RunClient`; do not select a CLI,
   app-server, backend, or protocol-repair helper from application orchestration.
1. Choose the request kind by what the task reads. `AgentRequestKind::TextGeneration`
   answers from the prompt alone, such as a title or a one-word decision, and is sent
   without tools, repository instruction files, or workspace policy. Use
   `AgentRequestKind::UtilityPrompt` when the task inspects the worktree or follows
   repository guidance.
1. Inject `&dyn RunClient` into the smallest workflow helper that needs deterministic
   coverage and test it with `MockRunClient`.
1. Background work captures purpose and ownership with `ag-worker::scoped_client`;
   nested utilities keep parent cancellation and never queue behind the session command
   awaiting them.
1. Keep provider routing, protocol repair, usage aggregation, and runtime cleanup in
   `ag-agent`.

## Add a Keybinding or Mode Interaction

1. For text editing, add the semantic command in `apps/agentty/src/domain/input.rs` and
   map terminal keys once in `apps/agentty/src/runtime/mode/input_key.rs`.
1. Let context-specific input modes intercept only their own actions before falling back
   to the shared mapping.
1. Change prompt composer state in the pure reducer of
   `apps/agentty/src/runtime/mode/prompt.rs` and request app work as an effect, so unit
   tests need no `App`.
1. Update other handlers in `apps/agentty/src/runtime/mode/`, or the cross-mode overlay
   dispatch in `apps/agentty/src/runtime/key_handler.rs`.
1. Extend `apps/agentty/src/presentation/app_mode.rs` for a new mode and
   `apps/agentty/src/presentation/help_action.rs` for help content.
1. Update `docs/site/content/docs/usage/keybindings.md`.

## Add a Feature Entry

The `/features/` page lists every `.md` file in `content/features/`: the `features.html`
template iterates `get_section(path="features/_index.md")` pages by `weight`, lower
weights first. The homepage feature card in `index.html` is hardcoded and curated
separately. To add a feature:

1. Add an E2E test with the `FeatureTest` builder and `.zola(...)` in
   `apps/agentty/tests/e2e/`, following `skills/write-feature-tests/SKILL.md`. Its first
   run writes `content/features/<name>.md` with this front matter:
   ```toml
   +++
   title = "Feature title"
   description = "One-line description shown on the card."
   weight = <ordering number>

   [extra]
   gif = "<name>.gif"
   +++
   ```
1. Record the GIF into `static/features/` with the `e2e-container` hook described in
   `skills/refresh-feature-recordings/references/recording.md`. Do not add or keep the
   feature page until the matching GIF exists.
1. Create the same-named PNG poster and inspect it. Successful GIF regeneration removes
   the previous poster so it cannot go stale; recreate and inspect it whenever the GIF
   changes.
1. Run `prek run zola-check --all-files --hook-stage manual` to verify the features page
   renders the new entry.

## Add or Change Database Schema

1. Add a new `NNN_description.sql` migration in the owning crate's `migrations/`
   directory, `crates/ag-store/migrations/` for Agentty's own database; the
   `check-migrations` hook rejects an edited or misnumbered one.
1. Keep query changes in the owning crate's store module.
1. Update user-facing docs affected by status or model behavior changes.

## Add a New UI Page or Component

1. Add the page in `apps/agentty/src/ui/page/` or component in
   `apps/agentty/src/ui/component/`, and wire pages into
   `apps/agentty/src/ui/router.rs`.
1. For a new `AppMode`, extend `apps/agentty/src/presentation/app_mode.rs` and add a key
   handler in `apps/agentty/src/runtime/mode/`.

## Change run execution

1. Update shared lifecycle contracts in `ag-contracts` and provider behavior in
   `ag-agent`.
1. Keep mailboxes, session runtime ownership, scheduling, cancellation, and recovery in
   `ag-worker`; implement product-specific question, Git, forge, and UI policy in the
   host adapter.
1. Construct `ag-agent` adapters only inside `ag-runtime`; applications configure
   workers.
1. Extend headless contract tests and the affected Agentty workflow tests. Changes to
   operation persistence also need `ag-store` adapter tests.

## Contributor Checklist for Architecture-Safe Changes

1. Follow [Application Layers](@/docs/architecture/application-layers.md#layer-rules)
   for layer ownership and
   [Application Boundaries](@/docs/architecture/application-boundaries.md) for
   external-system injection.
1. Update the relevant user guide for visible changes and the canonical architecture
   page when its contracts change, including the runtime key-types table and the
   boundary table.
1. Reuse cached derived data on render hot paths; measurement and painting must agree.
1. Run the required gates in root `AGENTS.md`.
