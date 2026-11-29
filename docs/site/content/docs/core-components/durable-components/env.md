+++
title = "Env"
description = "The session-owned workspace where turns execute."
weight = 9
+++

An Env is the workspace where model work executes. Turns run in a session's local
worktree, shared by every task in that session and isolated from the main repository
checkout. A session can also keep separate task worktrees, each on its own branch, where
standalone
[execution graph](@/docs/architecture/execution-graphs.md#standalone-worktrees) nodes
run beside the session's own work. Remote execution is not implemented.

## Connections

```mermaid
flowchart LR
  S[Session] -->|owns and identifies| E[Env]
  T[Task] -->|attempts run in| E
  N[Execution Graph node] -->|references and leases| E
  H[Host] -->|resolves before each turn| E
  E -->|working directory| W[Run Worker]
```

## Identity

`EnvId::SessionWorktree` identifies the shared Env by the full persisted
[session](@/docs/core-components/durable-components/session.md) ID. `Session::env_id()`
and `Task::env_id()` expose the same identity for every task in that session. The
session's existing ownership supplies this binding; there is no separate Env record.

`EnvId::TaskWorktree` identifies a task worktree by its session and a worktree ID that
is unique within that session. `EnvId::session_id()` names the owning session for both
kinds. A task worktree has its own branch, `wt/<session>-<worktree>`, and a directory of
the same name beside the session worktree. Both use the first eight characters of each
ID, so a session cannot reserve two worktree IDs that share that prefix.
`TaskWorktreeId::for_node` derives a graph node's worktree ID from a hash of its graph
and node identities, so no model- or user-written text reaches a branch or directory
name. Graph validation also refuses any other ID that is not 1 to 64 ASCII letters,
digits, or `-`, as a graph started through the session API could name one.

## Task Worktree Records

Each task worktree has a record naming the graph node that reserved it, the branch it
starts from, and the commit that branch pointed at when the worktree was created. The
record also tracks how far creation or removal got:

| State      | Meaning                                                                         |
| ---------- | ------------------------------------------------------------------------------- |
| `creating` | The worktree may be missing or partly made; discard what is left and create it. |
| `ready`    | The worktree exists and may hold commits; keep it.                              |
| `removing` | Removal started; finish removing it and never use it.                           |

A session keeps at most `TASK_WORKTREE_LIMIT` (10) task worktrees, counting ones still
being created or removed, so parallel writers cannot fill the disk. A graph node's claim
checks the limit and records the worktree in its own transaction. The base commit is
fixed once, when the host creates the worktree, so a retry starts from the same commit;
a `ready` record always has one. A record goes to `removing` only while no queued or
running execution works in its worktree, after the host read what the worktree holds;
[removal](@/docs/architecture/execution-graphs.md#standalone-worktrees) frees the place
once the directory and branch are gone.

## Resolution

Before a turn executes, the host resolves a `ResolvedEnv` with the validated branch,
working directory, and protected main checkout. Bare repositories have no main checkout
to protect. Identity alone does not mean a workspace is ready: draft setup,
missing-directory failures, and isolation checks retain their existing behavior. The
session's project and base-branch metadata remain authoritative; resolution does not
freeze a base revision or move a branch. A task worktree must be on its own branch and
apart from the main checkout.

## Ownership

The session owns provisioning, branch operations, and cleanup. Task completion does not
remove the workspace, and attempts in the session worktree remain serialized through the
session worker; attempts in a task worktree run beside it and commit only on the
worktree's branch, which is never pushed. An Env does not select an agent, create a
separate conversation, or grant permissions.
[Execution graph](@/docs/architecture/execution-graphs.md#execution-requirements) nodes
share an Env as readers or hold it exclusively as writers.

Deleting or canceling a session removes its task worktrees' directories and branches; a
directory or branch that is already missing counts as removed. Deletion drops the
records with the session. Cancellation deletes each record only after its directory and
branch are gone. A worktree whose removal fails keeps its record in the `removing`
state, so it still counts toward the limit.
