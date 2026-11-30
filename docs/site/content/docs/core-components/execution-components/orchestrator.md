+++
title = "Orchestrator"
description = "How an orchestrated session's chat turn reads its graphs, asks for graph actions, and hears what settled."
weight = 6
+++

The orchestrator is the chat turn of a session whose first graph proposal was approved:
it reads a bounded status brief of the session's
[execution graphs](@/docs/core-components/durable-components/execution-graph.md) and may
answer with graph directives. The host checks each directive against what the brief
showed and applies it through the control plane, so the user steers several graphs in
plain chat while the model gains no authority the user lacks. Agentty implements it in
its app layer; `ag-protocol` defines the brief and directive types.

## Connections

```mermaid
flowchart TD
  U[User message] -->|starts| T[Session turn]
  B[Brief and scope] -->|read at turn start| T
  T -->|worker records pending or refused| D[(Directive records)]
  D -->|reducer applies as orchestrator| G[Command Gateway]
  D -->|start, expand, extend| S[(Store transaction)]
  G --> X[Execution graphs]
  S --> X
  X -->|settlements| E[(Events)]
  E -->|notice| C[Chat]
  E -->|unclaimed events| B
```

## Turns

- A session orchestrates once its
  [session orchestration](@/docs/core-components/durable-components/session-orchestration.md)
  row exists, read from the row alone.
- Each turn that answers a chat message the user wrote carries an `OrchestratorBrief`,
  which the worker builds when the turn starts: a new or queued message, answers to
  questions, or a shown message from a device. Prompts the host composes, such as
  `/apply`, automatic fixes, task messages, and graph nodes, carry none, and a brief
  that cannot be read lets the turn run without one.
- Only such a message starts an orchestrator turn; a settlement never does.
- A terminal message reaches the orchestrator unless `n` moved it to a waiting item; the
  session API keeps answering waiting items first, and no orchestrator mutation is
  served to remote devices.

## Brief and Scope

The brief reads only this session's state, projecting each graph's progress once and
saying it is partial when a graph changed meanwhile. It lists the graphs a new graph
request may extend, each node's agent, status, parent, environment, error, and waits,
the items waiting for a reply, the session document's newest entries, the agent catalog,
outcomes of earlier directives, unclaimed events, and pool, worktree, and writer use.

| Part          | Bound                            |
| ------------- | -------------------------------- |
| Graphs        | 8, of up to 16 nodes each        |
| Waiting items | 8                                |
| Notes         | 3 KiB                            |
| Events        | 16, their excerpts sharing 4 KiB |
| Whole brief   | 12 KiB                           |

Over the whole bound it drops notes, then agent descriptions, then nodes of settled
graphs, then the oldest graphs; limits and waiting items stay. Every string from a node,
note, error, or agent is untrusted: it is cleaned, bounded, and escaped, and node errors
lose home-directory paths and credential-like words. The turn's `OrchestratorScope`
keeps exactly the handles and identifiers the bounded brief lists, so a directive can
name nothing the turn was not shown.

## Directives

The worker reads at most 8 directives of a response, at most 2 of them structural and
one expansion per graph. It resolves each against the scope into the exact execution,
output version, or revision the brief showed and records it `pending` or `refused` in
the transaction that persists the turn. The reducer then applies the pending ones of
that batch only, each under an action identity from its batch and position, after
checking its target is still the one the turn saw.

| Directive       | Applied through                             | Rule                                              |
| --------------- | ------------------------------------------- | ------------------------------------------------- |
| `start_graph`   | A proposal written and approved in one step | Up to 8 nodes, budgeted from the pool             |
| `expand_graph`  | The same, at the revision the brief showed  | Up to 8 nodes                                     |
| `withdraw_node` | Command Gateway                             | Node never started                                |
| `cancel_node`   | The user's confirmation                     | Never applied on the model's word                 |
| `answer_node`   | Command Gateway, as a node continuation     | A written answer, or the user's message unchanged |
| `accept_output` | Command Gateway                             | Only in a turn answering the user's own message   |
| `resume_graph`  | Command Gateway                             | Graph paused                                      |
| `extend_budget` | A store transaction allotting from the pool | 1 to 100 calls; not a completed graph             |

- A structural directive becomes task-conversation nodes in a proposal whose identity
  starts with `orchestrator:`, which every surface of the user's pending proposal skips.
  It is refused when the session's graphs would hold more than 32 unsettled nodes, a new
  graph would get less than a call per node from the pool (up to 48), the session is in
  a state a `/graph` approval refuses, or the user's own proposal is generating or
  waiting.
- A written answer reaches the node framed as the orchestrator's, never the user's.
- A cancel waits as `awaiting_confirmation`; the session view asks, and only the user's
  confirmation admits it for that exact execution.
- Every writer a directive adds works in the session worktree
  (`ORCHESTRATOR_WRITERS_SHARE_SESSION_WORKTREE`).

Each outcome is a `[Graph]` or `[Graph Refused]` notice in chat, and the next brief
reports it. The
[Command Gateway](@/docs/core-components/control-plane/command-gateway.md) admits only
its allowlist from the orchestrator initiator; the store transactions of structural
directives and extensions guard the rest.

## Settlement Events

The host reconciles an orchestrated session's events with the stored state of each graph
a proposal launched: when its driver starts, after every pass, as nodes settle, and
after a withdrawal, which may complete a graph no driver runs. Each node whose latest
execution succeeded, failed, or asked, and each completed graph, gets one event with a
cleaned excerpt. A success or failure also gets a `[Graph]` notice in chat; a question
or an output awaiting approval keeps its own notice. The next user turn's brief lists
the unclaimed events, oldest first, and that turn claims them when it persists. See
[Session Orchestration](@/docs/core-components/durable-components/session-orchestration.md)
for the records and
[Execution Graphs](@/docs/architecture/execution-graphs.md#orchestrated-sessions) for
the design reasons.
