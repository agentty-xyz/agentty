+++
title = "Node Pull Request"
description = "The saved record of the draft pull request of one generation of a task worktree's branch, and a session's decision to publish."
weight = 13
+++

A node pull request records the draft pull request of one generation of a
[task worktree's](@/docs/core-components/durable-components/task-worktree.md) branch,
and a session's publish decision records which remote and repository its user allowed.
`ag-store` keeps them beside pure decisions in `ag-session` and lease pushes in
`ag-git`, so publishing can resume after a restart without repeating a step. These
records exist, but no workflow writes them yet, so no node branch is pushed.

## Connections

```mermaid
stateDiagram-v2
  [*] --> publishing: intent recorded
  publishing --> pushed: remote holds it
  pushed --> open: found
  pushed --> merged: found finished
  pushed --> closed: found finished
  open --> merged
  open --> closed
  merged --> [*]
  closed --> [*]
```

`merged` and `closed` are final; a later attempt starts the next generation.

## Records

- **Node pull request:** keyed by session, worktree, and generation from 1, with the
  graph node, state, remote, head and base branches, the base worktree when it builds on
  another, the intended and pushed commits, the forge's identifier, kind, address,
  title, and draft flag, and a problem of at most 300 characters that says why
  publishing is stuck. It outlives its worktree and is deleted with its session.
- **Publish decision:** one per session, naming the remote and the normalized repository
  URL the user's confirmation named, and whether they allowed it. Consent covers only
  that remote and repository.

## Guarantees

- Every transition names the generation the caller read and is a compare-and-set on its
  stored state and commits, so a host that restarts between two steps repeats none, and
  a late answer about an earlier generation changes nothing.
- A push is recorded only for the commit the host intended, and a lookup only after the
  push. A new intent replaces only the intent it read, and pushes again in place.
- A merged or closed generation is never opened again; the next generation expects the
  remote branch to hold the commit the last one pushed.
- An intent that builds on another session's work is refused.

## Decisions Around the Records

- `NodePublishReadiness::decide` names the first `NodePublishWait`, checking consent,
  then the forge, then the worktree, then its base. Only GitHub remotes qualify. The
  worktree must be ready and settled (`ExecutionGraph::worktree_settled`: the owner
  succeeded and no node of the worktree still waits or runs), clean, on its own branch,
  with commits whose messages are all in their cleaned form. A session-branch base must
  be published and hold the base commit; a stacked base must be open on its pushed
  commit, and one closed, merged, or pushed again stops the worktree.
- `NodePublishStep::next` decides each step from the latest record and the local head,
  and never begins a new intent over one not yet resolved against the remote;
  `NodePushNext::after_remote_read` decides after a push or a read of the remote's head.
- `GitClient::push_commit_with_lease` pushes one exact commit with an explicit expected
  remote value, never a bare `--force-with-lease`, and `GitClient::remote_refusal`
  refuses a remote that is missing, a mirror, has several URLs, or pushes elsewhere than
  it reads from.
- `NodePullRequestText::compose` puts host lines before the commit message cleaned by
  `clean_forge_title` and `clean_forge_markdown`, which strip hidden characters and
  markup that could hide text, and break every mention and issue reference in the text
  itself.

See [Execution Graphs](@/docs/architecture/execution-graphs.md#standalone-worktrees) for
why standalone work stays on its own branch.
