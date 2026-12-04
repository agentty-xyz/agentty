+++
title = "Task Worktree"
description = "The saved record of a standalone graph node's own worktree and branch: its owner, base, state, and size."
weight = 10
+++

A task worktree is a worktree and branch of a
[session](@/docs/core-components/durable-components/session.md), apart from the session
worktree, where a standalone
[execution graph](@/docs/core-components/durable-components/execution-graph.md) node and
its children work. Its record names the node that reserved it, where it starts, how far
creation or removal got, and what it takes on disk, so after a restart the host knows
what to discard, keep, or finish removing.
[Env](@/docs/core-components/durable-components/env.md) covers its identity and names.

## Lifecycle

```mermaid
stateDiagram-v2
  [*] --> creating: claim reserves it
  creating --> ready: prepare created it
  creating --> removing: interrupted
  ready --> removing: retired
  removing --> ready: put back
  removing --> creating: put back, no checkout
  removing --> [*]: record deleted
```

## Record

| Field       | Meaning                                                                          |
| ----------- | -------------------------------------------------------------------------------- |
| Owner       | The top-level node that reserved it, its only creator                            |
| Base branch | The branch it starts from                                                        |
| Base commit | That branch's tip when it was created, fixed so a retry starts there             |
| Restack     | While its branch moves to a new base: the old head, base branch, and base commit |
| State       | `creating`, `ready`, or `removing`                                               |
| Size        | Last measured bytes, a lower bound when the walk stopped early                   |

A `creating` worktree may be partly made and is created again when its owner is retried;
a `removing` one is never used until its removal ends or is put back.

## Reservation

- A top-level `ExclusiveWrite` node asks for one with `"environment": "standalone"`; its
  children share it. Each worktree has one top-level node, a writer with
  `SessionWorkflow` post-processing, since only its commit puts its work on the branch.
- The owner's claim checks the limit and reserves the record as `creating` in the
  claim's transaction. A session keeps at most `TASK_WORKTREE_LIMIT` (10), counting ones
  being created or removed. Children wait until it is `ready`, and a record another node
  owns, or whose names it shares, leaves the node waiting with `WorktreeConflict`.
- `prepare` creates it under the worktree cleanup lane and a session status lease. It
  refuses a branch of its name that does not point at the recorded base commit, and
  tells the session chat once the worktree is ready.

## Base

`ExecutionGraph::task_worktree_base` picks the base from the owner's direct
dependencies:

| Dependency                       | Base                                           |
| -------------------------------- | ---------------------------------------------- |
| A node in another task worktree  | That worktree's branch, so the worktrees stack |
| A writer in the session worktree | The session branch                             |
| None of these                    | The session's base branch                      |

Two bases left is `GraphContractError::MultipleBases`, and a writer outside the worktree
that a dependency names must commit its work
(`GraphContractError::UncommittedDependency`). Nodes amend the branch's one commit with
commit hooks in their own runtime sandbox. The commit message goes through
`clean_forge_commit_message` before Agentty's trailer, and one that cleans to nothing
reads `Update node` and the start of the worktree's id. Commits made before the cleaner
last changed are
[reworded](@/docs/core-components/durable-components/node-pull-request.md#rewording)
before the branch is published. Only the publishing that
[Node Pull Request](@/docs/core-components/durable-components/node-pull-request.md)
describes pushes the branch, and nothing records the user's decision for it yet.

### Restack

Only a restack moves a `ready` worktree's base. Before the host rebases the branch, one
write records the branch head and the base it read and sets the new base, and only while
the record is `ready`, stores no restack, and still has that base. A commit made after
that write already belongs to the new base, and after a crash the stored restack lets
recovery either keep the new base once the branch was rebased or put the old base back
exactly. A worktree with a restack stored is in use and does not retire until the
restack is finished or abandoned; a removal put back keeps the restack. While a fixer
node resolves the conflicts of a restack, the worktree holds the new base with the
node's changes applied and admits no other node.

## Removal

`SessionManager::remove_task_worktree` reads what a worktree holds before changing
anything and keeps work its reason may not discard; an interrupted or ownerless record
goes while its work stays on disk. The record moves to `removing` only in a write
transaction, like a claim's, while no queued or running execution works there, so a
claim either precedes the removal or finds the worktree being removed.

| Reason          | When                                                                 | Drops uncommitted | Drops commits |
| --------------- | -------------------------------------------------------------------- | ----------------- | ------------- |
| `Unfinished`    | A removal was cut off; work found puts it back                       | No                | No            |
| `Interrupted`   | Its creation failed or was cut off                                   | Yes               | No            |
| `Ownerless`     | Its record predates graph owners                                     | No                | No            |
| `OwnerCanceled` | The user confirmed canceling its owner or graph, in this run         | Yes               | No            |
| `OwnerStopped`  | Its owner ended any other way                                        | No                | No            |
| `SessionEnded`  | The session merged, was archived, or was canceled without confirming | No                | No            |
| `Integrated`    | Its node pull request merged at the commit its branch points at      | No                | Merged only   |
| `Discarded`     | The user pressed `d`                                                 | When typed        | When typed    |

- The cancel confirmation is kept in memory only, so after a restart a canceled owner's
  worktree keeps its changes.
- `Integrated { merged_head }` carries the commit the forge showed at the head of the
  merged pull request. Removal under the cleanup lane applies it only while the branch
  points at `merged_head`, the checkout is on the branch, and the folder is clean; the
  branch is then deleted at that same commit. See
  [Freeing a Merged Worktree](@/docs/core-components/durable-components/node-pull-request.md#freeing-a-merged-worktree).
- A stopped owner's worktree also stays while an unstarted node still works in it or
  starts from its branch.
- Removal deletes a real folder without following links in it, and deletes the branch
  only while it still points at the commit removal read and nothing is checked out on
  it, so a commit or checkout made meanwhile keeps the worktree.
- The driver reconciles a session after each pass that settled or failed nodes and when
  it stops; startup reconciles every session that keeps a worktree. The chat hears once
  of work left on disk, a worktree put back, or a failed removal.
- Deleting a session, or a session cancel the terminal confirmed, removes every task
  worktree without reading what it holds. A failed removal keeps its record `removing`,
  so it still counts toward the limit.

## Space

After nodes settle, a background walk measures each ready worktree with its nodes'
attempt directories, stopping at 250,000 entries per directory, and harness directories
of superseded attempts go. Freeing space always asks the user; see
[the graph inspector](@/docs/usage/workflow.md#execution-graph-inspector) for `d` and
`f`, and
[Graph Resources](@/docs/core-components/execution-components/graph-resources.md) for
the limit and disk waits.
[Graph Machinery](@/docs/core-components/component-map.md#graph-machinery) shows how the
graph components fit together.
