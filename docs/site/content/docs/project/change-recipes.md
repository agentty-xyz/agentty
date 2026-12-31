+++
title = "Change Recipes"
description = "The steps of two recurring changes to the Agentty tools: adding a built-in model to the router, and adding or changing the schema of a tool's database."
weight = 5
aliases = [ "/docs/architecture/change-recipes/"]
+++

<a id="project-change-recipes"></a> These changes touch several places. Each recipe
lists them in order. For which package owns a change, read
[Packages](@/docs/project/packages.md).

<!-- more -->

## Add a Built-in `ag-router` Model

1. Add the model's wire capabilities and reasoning mapping to its `ProviderSpec` preset
   in `crates/ag-router/src/preset.rs`. A provider that needs no new wire behavior needs
   no code: hosts describe it with a `ProviderSpec`.
1. Add local HTTP tests for schema format, capabilities, reasoning fields, and error
   mapping, and a golden request to the protocol's conformance suite under
   `crates/ag-router/tests/`.
1. Expose it through `ag-harness` configuration only if the harness supports its
   capabilities.

## Add or Change Database Schema

1. Add a new `NNN_description.sql` migration in the owning crate's `migrations/`
   directory; the `check-migrations` hook rejects an edited or misnumbered one.
1. `ag-sync` has a Postgres and a SQLite store. Change both: Postgres migrations are in
   `crates/ag-sync/migrations/` and SQLite ones in `crates/ag-sync/migrations/sqlite/`.
1. Keep query changes in the owning crate's store module. After changing a checked query
   or a migration of `ag-harness`, regenerate its query metadata as the
   [metadata skill](https://github.com/agentty-xyz/agentty/blob/main/skills/regenerate-sqlx-metadata/SKILL.md)
   says.
1. Update the documentation of the tool whose stored data or behavior changed.
