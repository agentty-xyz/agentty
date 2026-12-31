---
name: regenerate-sqlx-metadata
description: Regenerate committed SQLx offline query metadata for ag-harness after changing checked queries or migrations, using disposable databases under target/sqlx/.
---

# Regenerate SQLx Metadata

Use this skill when a change adds, edits, or removes a checked SQLx query macro, or a
migration the checked queries depend on. Install the SQLx CLI first, at the `sqlx`
version `Cargo.lock` records: `cargo install sqlx-cli --locked --version <version>`;
`mise.toml` does not pin it. The commands below reset disposable databases under
`target/sqlx/`; never point them at a real database. Preserve the committed metadata so
checked macros keep working offline.

## Steps

1. The committed metadata directory is `crates/ag-harness/.sqlx/`; keep the cache in the
   crate containing the checked queries.

1. For harness queries, which have their own migrations and metadata cache, run from the
   repository root:

   ```sh
   mkdir -p target/sqlx
   sqlx_database_url="sqlite://${PWD}/target/sqlx/ag-harness.sqlite"
   (
     cd crates/ag-harness
     DATABASE_URL="${sqlx_database_url}" cargo sqlx database reset -y
     DATABASE_URL="${sqlx_database_url}" cargo sqlx prepare -- --all-targets
   )
   ```

1. Review the changed `.sqlx/` files together with the query changes, then validate
   through `skills/validate-changes/SKILL.md`.

## Handoff

Report the crates whose metadata was regenerated, the `.sqlx/` files added, changed, or
removed, and the checks run.
