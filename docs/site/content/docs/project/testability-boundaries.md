+++
title = "Testability Boundaries"
description = "How Agentty packages stay testable without live services: which external systems sit behind an interface, and what each kind of test proves."
weight = 5
aliases = [ "/docs/architecture/testability-boundaries/"]
+++

<a id="project-testability"></a> Put external systems behind an interface, so tests
control failures, ordering, and time without live providers or host-dependent results.
Use real adapter tests to verify the boundaries themselves.

<!-- more -->

## Where the Boundaries Are

<a id="project-testability-boundaries"></a> The main interfaces a test can replace:

| Package       | Boundary                                            | Contract                                 |
| ------------- | --------------------------------------------------- | ---------------------------------------- |
| `ag-router`   | Provider credentials, embedding models              | `CredentialSource`, `EmbeddingProvider`  |
| `ag-harness`  | Model calls, files, shell commands                  | `Model`, `FileSystem`, `BashExecutor`    |
| `ag-sync`     | Persistence, embedding, delivery of notices, time   | `Store`, `Embedder`, `Notifier`, `Clock` |
| `ag-vision`   | The pull request and its review                     | `PullRequestHost`                        |
| `ag-worktree` | Files, Git, and processes of the worktree collector | `Host`                                   |
| `ag-release`  | Processes and files of a release build              | `ProcessRunner`, `FileSystem`            |

The [terminal ADE](@/docs/architecture/application-boundaries.md) has a list of its own.

## Rules for Tests

<a id="project-testability-rules"></a>

- Unit tests live in sibling `*_test.rs` modules. Shared fixtures remain test-only, and
  public integration tests exercise supported APIs without exposing private code.
- Use `mockall` mocks or a hand-written fake at the narrowest useful boundary. Test
  ordering, failure, cancellation, and retries through it.
- Use isolated real systems for behavior a mock cannot show, such as a real SQLite file,
  a throwaway Postgres, or a real Git repository.
- Keep production defaults intact; a test selects its fakes through composition.

## What Each Test Proves

<a id="project-testability-proof"></a>

- **Stores:** Sync's memory, SQLite, and Postgres stores run the same contract tests, so
  a rule holds on each of them.
- **Providers and transports** are tested against local HTTP servers or injected
  provider events. Live provider behavior and native sandbox enforcement need separate
  qualification: mocks cannot prove them, and missing native infrastructure is a failed
  qualification, not a skipped check.
- **Trace export** is tested against local HTTP receivers, which check the OTLP payloads
  and an exporter's failure.
- **Terminal programs** run in a real pseudo-terminal through
  [Testty](@/docs/testty/_index.md), with scripted providers.

## Provider Response Replay

<a id="project-testability-replay"></a> Hand-written response tests in `ag-router` and
`ag-harness` cover only the shapes their authors expected. Replay fixtures are the
format for adding responses providers actually send: each holds responses in the
exchange-recording format, which a local server sends back byte for byte, and a
committed expectation of what the router decodes. Each fixture's `source` says whether
it was `recorded` or `reconstructed`. Capture with `AG_HARNESS_EXCHANGE_DIR`, then scrub
the capture into a fixture as `crates/ag-router/tests/fixtures/replay/README.md`
describes. A fix to how a provider response is read commits its capture as a regression
case.

## Prompt Behavior

<a id="project-testability-prompts"></a> Scripted cases grade each instruction a model
reads, with deterministic graders and no call to an external model. Grades are
regression signals, not a proof of correctness. The
[evaluation workflow](https://github.com/agentty-xyz/agentty/blob/main/skills/evaluate-prompts/SKILL.md)
describes the cases and the optional run on a local model.
