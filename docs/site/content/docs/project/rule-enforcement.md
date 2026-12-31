+++
title = "Rule Enforcement"
description = "How Agentty enforces project rules with Clippy, ast-grep, xtask checks, contract tests, and AGENTS.md guidance, and how to add exceptions."
weight = 7
aliases = [ "/docs/contributing/rule-enforcement/"]
+++

<a id="rule-enforcement-introduction"></a> Agentty enforces each project rule with the
cheapest automated check that can decide it. Instructions in `AGENTS.md` cover only the
judgement that no tool can make.

<!-- more -->

## Enforcement Levels

<a id="rule-enforcement-levels"></a> Each rule lives at the lowest level that can decide
it. Lower levels run earlier, cost less to maintain, and explain themselves through
their own failure messages.

| Level | Home                                                                | Decides                                                     |
| ----- | ------------------------------------------------------------------- | ----------------------------------------------------------- |
| 1     | `[workspace.lints]` in `Cargo.toml`, `clippy.toml`, `.rustfmt.toml` | Anything a rustc or Clippy lint, or a formatter, covers     |
| 2     | ast-grep rules in `lint/rules/`                                     | One file's syntax: banned calls, imports, attributes        |
| 2     | `xtask` `check-*` tasks                                             | Cross-file facts: manifests, the dependency graph, Git      |
| 2     | Contract tests in the owning crate                                  | Facts only running code can see, such as SQLite query plans |
| 3     | The nearest `AGENTS.md`                                             | Judgement no tool can decide                                |

Level 1 is preferred over level 2, and an ast-grep rule over a new `xtask` task. A rule
moves to a lower level when a tool gains the ability to check it, and back to
`AGENTS.md` when its exceptions stop fitting the check's configuration.

## Where Failures Appear

<a id="rule-enforcement-failures"></a> Every level reports through a `prek` hook, so
local runs and CI fail the same way:

- **Clippy and rustfmt:** the `clippy` and `rustfmt` hooks.
- **ast-grep:** the `ast-grep` hook checks the rules, and `ast-grep-test` checks their
  examples under `lint/rule-tests/`. The hook also scans the workflows, composite
  actions, and `.pre-commit-config.yaml`, where the `no-tool-install-outside-mise` rule
  rejects installing a tool that `mise.toml` pins any other way than through `mise`.
  `rustup` and `actions/setup-node` for npm publishing stay allowed, and the generated
  `release.yml` is ignored.
- **`xtask` checks:** a dedicated hook per check, such as `check-manifests`,
  `check-layout`, `check-standards`, `check-instructions`, or `check-inventory`.
- **Contract tests:** the owning crate's ordinary test suite.

Each failure message names the fix. Read it before looking anywhere else.

## Exceptions

<a id="rule-enforcement-exceptions"></a> An exception lives in the check's
configuration, with a reason, and never at the call site. Clippy rejects `#[allow]`, and
ast-grep rules reject `#[expect(clippy::...)]` and `ast-grep-ignore` comments.

- **Clippy:** a lint threshold in `clippy.toml`, or the lint stays off.
- **ast-grep:** a narrower `files` or `ignores` scope, explained in the rule's `note`.
- **`xtask` and contract tests:** a named allowlist constant with one reason per entry.
- **SonarQube:** a rule exception in `sonar-project.properties`, with a comment
  explaining why the rule does not apply.

`#[expect(<rustc lint>, reason = "...")]` stays available for rustc lints such as
`unsafe_code`, where the exception is a reviewed property of one site.

## Sharing a Check

<a id="rule-enforcement-sharing"></a> A check that a workspace importing Agentty's
standards must also run lives in a library under `crates/`, so the workspace calls the
same code instead of copying it. `xtask check-layout` is a thin caller of the layout
check in `ag-layout`, which a consumer depends on as a git dependency of this repository
under `[dependencies]` of its own tooling, such as a maintenance binary, and calls
there. The lockfile pins the commit, so it moves together with the imported standards:

```rust
if let Err(violations) = ag_layout::check_workspace() {
    eprintln!("{violations}");
    std::process::exit(1);
}
```

`check_workspace` reads `cargo metadata` of the workspace enclosing the current
directory. A caller that already holds `cargo metadata --no-deps --format-version 1`
output passes it to `ag_layout::check_metadata` instead. The rules are the first two of
the "Repository Layout" standard.

`xtask check-instructions` shares the instruction check of `ag-instruction` the same
way; the crate's documentation states the inputs a caller supplies.

`xtask worktree-gc` shares the worktree collector of `ag-worktree` the same way; the
crate's documentation states what it removes and how a consumer tests its own caller.

## Proposing a Rule

<a id="rule-enforcement-proposing"></a> Propose a rule when a review keeps repeating the
same comment, a fixed bug class could come back, or an `AGENTS.md` line could be checked
mechanically. State it as a predicate: the paths it covers, what it forbids or requires,
the allowed exceptions, and the fix. A rule that needs words such as "focused" or "when
clearer" stays in `AGENTS.md`.

The `enforce-rules` skill in `skills/enforce-rules/SKILL.md` walks through choosing the
level, measuring existing violations, writing the check, and removing the instruction it
replaces.

## Reusable Standards

<a id="rule-enforcement-reusable-standards"></a> `standards.toml` at the repository root
names the part of these rules that holds in any Cargo workspace, so downstream
workspaces that follow the same standards can vendor it at a pinned commit instead of
copying it by hand. It exports the formatter and Clippy configuration, the pinned
toolchain, the shared contributor tools, the `[workspace.lints]` tables, the ast-grep
rules in `lint/rules/shared/` with their tests, whole skills, and `AGENTS.md` sections
named by heading. Rules that name this workspace's crates or paths stay in
`lint/rules/workspace/`.

Its `[design]` table lets another workspace's pages share the same look, and its
`[tools]` table lets another workspace install the same contributor tools through mise.
The manifest's comments say what each key holds.

<a id="rule-enforcement-compiler-cache"></a> A consumer that builds through the shared
compiler cache receives three files: `.cargo/rustc-wrapper.sh` and
`.cargo/cc-wrapper.sh`, which run Rust and build-script C compiles through `sccache`
when it is installed, and `.cargo/compiler-cache.toml`, which sets
`build.rustc-wrapper`, `env.HOST_CC`, and the `trim-paths` profile entries that let a
workspace crate's result be reused in another checkout. The last file is not a whole
`.cargo/config.toml`: the consumer keeps its own and includes the export with
`include = ["compiler-cache.toml"]`, so tables such as `[resolver]` stay there, and its
own values win over the exported ones. Cargo reads the wrapper paths relative to the
directory above `.cargo/`, and the consumer keeps the scripts executable. The
nested-worktree caveat in `skills/setup-development/SKILL.md` applies to a consumer too.

Exported means portable. An exported section, skill, rule, guide, stylesheet, token
file, or text asset names no crate, hook, or repository path that only this workspace
has, unless the manifest exports that path too. A shared rule selects files by pattern,
such as `**/src/**/*.rs`, rather than by one of this workspace's directories. A design
export loads nothing from the network or from outside the export. The `check-standards`
hook enforces this, names the offending export, and checks that every path, skill, and
heading the manifest names exists, that every tool is pinned and locked, and that an
exported `.cargo/*.toml` sets only `build.rustc-wrapper` and `[env]` variables, each to
an exported file, and `[profile]` entries, and that this workspace's own
`.cargo/config.toml` includes it.
