# Contributing

Agentty encourages agent-assisted development. All contributions must follow the
applicable repository instructions. Contributors remain responsible for correctness,
review, and validation evidence, regardless of how a change was authored.

## Start Here

- Read [AGENTS.md](AGENTS.md) and each ancestor guide for the paths you change. These
  files define development policy and required quality gates.
- Use [skills/AGENTS.md](skills/AGENTS.md) to select the relevant task workflow. Read
  detailed references only when needed.
- Follow the [development setup](skills/setup-development/SKILL.md) to prepare a
  checkout: install [mise](https://mise.jdx.dev/getting-started.html) and run
  `mise install`, the one supported way to get the contributor tools that `mise.toml`
  and `mise.lock` pin. Use the [validation workflow](skills/validate-changes/SKILL.md)
  for test selection and the
  [SQLx metadata workflow](skills/regenerate-sqlx-metadata/SKILL.md) for checked
  queries.
- Read [rule enforcement](docs/site/content/docs/contributing/rule-enforcement.md) to
  learn where project rules are checked and how exceptions work.

## Preparing a Contribution

Keep changes focused, explain the resulting behavior, and report the checks run and any
remaining verification gaps. Follow the required gates in `AGENTS.md`; executable check
definitions live in [.pre-commit-config.yaml](.pre-commit-config.yaml). Review your
branch locally before you open its pull request, in the order
[deliver-changes](skills/deliver-changes/SKILL.md) sets.

For architecture changes, use the
[change recipes](docs/site/content/docs/architecture/change-recipes.md) and the
documentation routing in `AGENTS.md`. Use the
[Agentty E2E guide](apps/agentty/tests/e2e/AGENTS.md) for visible TUI scenarios.

## Database Tests

Tests that need Postgres, such as the pgvector smoke test in `crates/ag-sqlite/tests/`
and the Postgres store tests of `crates/ag-sync`, connect to a throwaway server and fail
without one; they never skip. The server needs Podman or Docker. Start it before
`test-workspace`, `coverage`, or a focused run of such a test, and stop it when you are
done:

```sh
prek run test-db-start --hook-stage manual
prek run test-db-stop --hook-stage manual
```

It runs Postgres 17 with pgvector 0.8.0 from the image digest pinned in
`container/test-db.sh`, on `127.0.0.1:54330` with its data in memory, so stopping it
removes every database. Tests read the address from `AGENTTY_TEST_DATABASE_URL` and
default to `postgres://postgres:postgres@127.0.0.1:54330/postgres`; set the variable to
use another server. CI starts the same server with `container/test-db.sh start` before
the coverage and full-suite steps. Agentty's command sandbox cannot start or reach it,
so the `local-sandbox` test profile skips these tests.
