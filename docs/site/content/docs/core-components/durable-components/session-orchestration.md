+++
title = "Session Orchestration"
description = "The saved records that let a session's chat orchestrate its graphs: the call pool, the directives its turns sent, and settlement events."
weight = 12
+++

Session orchestration records make a
[session's](@/docs/core-components/durable-components/session.md) chat turns act as its
[Orchestrator](@/docs/core-components/execution-components/orchestrator.md): one row
with the provider-call pool, the directives each turn sent, the user's pool extensions,
and the graph settlements the chat should hear about. `ag-store` keeps them, so a
directive is applied at most once and a settlement is announced once across restarts.
They are deleted with their session.

## Connections

```mermaid
stateDiagram-v2
  [*] --> pending: turn saved
  [*] --> refused: turn saved
  pending --> applied
  pending --> refused
  pending --> awaiting_confirmation: cancel
  awaiting_confirmation --> confirmed
  awaiting_confirmation --> declined
  awaiting_confirmation --> refused: moot or restart
```

The diagram shows what can happen to one directive after its turn is saved.

## Records

- **Orchestration:** inserted once, in the transaction that approves the session's first
  graph proposal, with a pool of 200 provider calls, the calls the chat allotted, and
  `enabled_at`. Later approvals and canceled proposals change nothing. The
  `automatic_turn_count` and turn cap columns are stored but unused.
- **Pool extension:** one record per action ID of the user's terminal-only
  `ExtendSessionCallPool`, so a redelivery adds nothing; the pool includes every
  extension.
- **Directive:** the batch and position of one directive, its resolved target, its state
  and detail, and whether a later brief reported its latest state.
- **Event:** a node that succeeded, failed, or asked, or a graph that completed, with
  its execution or revision, a cleaned excerpt of at most 1024 bytes, its chat notice,
  whether it was announced, and the turn that claimed it.

## Guarantees

- A pending directive is applied at most once. Startup refuses every directive a restart
  left pending or awaiting confirmation, and a failed refusal fails startup.
- A second cancel of an execution already asked about is refused, and a cancel whose
  execution ended before the answer closes as refused.
- An outcome counts as reported only while it still holds the state the brief showed.
- A structural directive allots exactly its new graph's budget from the pool, and an
  extension allots its calls and records the graph's budget extension, each in one
  transaction.
- Events are unique by session, kind, graph, node, and execution or revision, so a
  repeated reconcile, also from a second process, records nothing. Only executions
  created since `enabled_at` count; a canceled or withdrawn node records none, and a
  settlement not stored yet waits for a later reconcile.
- One transaction marks an event announced and appends its notice, so each notice is
  written exactly once.
- A turn claims exactly the events its brief listed when it persists; a turn that fails
  first leaves them for the next. An event of a kind this version does not know stays
  unclaimed.
