+++
title = "Command Gateway"
description = "Shared admission for terminal and programmatic session commands."
weight = 1
aliases = [ "/docs/core-components/command-gateway/"]
+++

The Command Gateway gives terminal and programmatic callers a shared entry point for
session workflow mutations. For ordinary messages, a pure application-layer planner
selects staging, starting, queueing, or resuming from submission intent and session
state. The gateway applies that plan through existing workflow handlers, which retain
their validation, persistence, and execution responsibilities. Other commands dispatch
directly to their existing handlers.

## Connections

```mermaid
flowchart LR
  T[Terminal] -->|direct call or mailbox| G[Command Gateway]
  A[Session API] -->|mailbox| G
  R[Remote control] -->|session API| A
  G -->|applies command| WF[Session workflows]
  WF -->|save| D[(Durable components)]
  WF -->|queue work| W[Run Worker]
```

## Commands and Identity

The gateway accepts session creation, prepared terminal prompts, ordinary and durable
messages, question answers, cancellation, staged starts, merge, and review publication.
It also accepts [task](@/docs/core-components/durable-components/task.md) creation,
ordinary and role-aware attempt submission, plan acceptance, and explicit completion.
For [execution graphs](@/docs/core-components/durable-components/execution-graph.md), it
accepts proposal generation, actions on an exact proposal version, explicit start,
cancellation, resume, node withdrawal, cancellation of one running node, node
continuation, acceptance of an exact result, and switching a session's orchestrator off
or on. Session, task, and graph reads remain separate queries.

Each request carries a fresh command ID and an initiator: terminal, session API, remote
control, or a session's
[orchestrator](@/docs/core-components/execution-components/orchestrator.md) applying a
graph directive its chat turn sent, whose output acceptance is recorded as the
orchestrator's. The orchestrator may admit only node withdrawal, node continuation,
result acceptance, and resume; the gateway refuses it every other mutation and delivery.
Durable messages, task attempts, and review publication also carry an operation
correlation. The command ID identifies one admission attempt; the durable operation ID
retains its existing deduplication semantics. For terminal and session API requests, the
initiator records provenance. For [remote-control](@/docs/usage/remote-control.md)
requests it also sets the scope: in the foreground turn that serves them, the gateway
refuses a mutation outside the set remote control serves, and answers a request that
names a session the host does not list as if the session did not exist. Reads that name
a session or another object carry the initiator too, so the same checks apply to them;
reads of the active project as a whole serve every caller. The remote-control server
checks the same limits before it asks the host.

## Delivery and Acknowledgement

The foreground task owns admission and application state. Programmatic callers use the
bounded session-runtime mailbox. Terminal actions can enter directly or use that same
mailbox; actions using the mailbox retain their order behind previously accepted
requests, while keeping terminal provenance.

Command payloads contain application inputs, separate from response channels. The
delivery envelope pairs each payload with its acknowledgement contract: admission,
prepared creation, or publication completion. Terminal composer modes become explicit
stage, start, or follow-up intent before admission; cancellation-only composer details
do not enter the message planner.

Acknowledgement follows the workflow. Ordinary message submissions return after
acceptance, while API creation of a materialized session waits for workspace
preparation. Terminal review publication returns after admission; API publication waits
for the worker's result. An accepted command does not necessarily mean its work has
completed.

Terminal prompts retain their draft-staging intent and attachments. API messages retain
their automatic start behavior. Busy ordinary chat uses an in-memory queue, while
durable submissions enter the serialized worker directly. See
[Message](@/docs/core-components/durable-components/message.md) for transcript storage
and visibility.

## Execution Boundary

Command admission routes requested actions; the
[Scheduler](@/docs/core-components/control-plane/scheduler.md) grants capacity to
eligible model turns. Workers retain per-session ordering through post-processing,
cancellation, and recovery. Model work follows
[Run Worker → Agent Runtime → Harness → LLM](@/docs/core-components/execution-components/execution-boundary.md).
