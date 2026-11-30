+++
title = "Node Pull Request"
description = "Stored records, pure decisions, the background check, and the lease push behind the draft pull request of a task worktree's branch."
weight = 13
+++

Node pull request records and the decisions around them hold the draft pull request of
one generation of a
[task worktree's](@/docs/core-components/durable-components/task-worktree.md) branch,
and a session's decision to publish. `ag-store` keeps the records, `ag-session` the pure
decisions, and `ag-git` the history read and the lease push. A background check decides
for each session whether its node worktrees may be published and pushes those that may,
but nothing records the user's decision yet, so no worktree gets that far, and the
forge's part, opening the pull request, is not built.

## Lifecycle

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

- **Node pull request:** keyed by session, worktree, and generation from 1, with its
  state, the intended and pushed commits, and a problem of at most 300 characters that
  says why publishing is stuck. Further columns, such as the forge's identifier and
  title, are stored but unused. The store reads the latest generation or any earlier
  one. It outlives its worktree and is deleted with its session.
- **Publish decision:** one per session, naming the remote and the normalized repository
  URL the user's confirmation named, and whether they allowed it. Consent covers only
  that remote and repository.
- **Session's Git directory:** `session.repository_common_dir`, the common Git directory
  the host resolved from the project's stored path, never from the session folder. It is
  recorded when the session makes its first node worktree, or, for an older session, the
  first time the check reads one, and then stands. A session folder leading to another
  repository makes no node worktree.

## Guarantees

- Every transition names the generation the caller read and is a compare-and-set on its
  stored state and commits: a push is recorded only for the commit the host intended, a
  lookup only after the push, and a new intent replaces only the intent it read, so a
  restart repeats no step and a late answer about an earlier generation changes nothing.
- A merged or closed generation is never opened again; the next generation expects the
  remote branch to hold the commit the last one pushed. An intent that builds on another
  session's work is refused.
- A finished generation's unresolved intent is accepted only until the next generation
  has pushed.

## Decisions Around the Records

| Item                                                                                           | Crate        | Decides                                                                                              |
| ---------------------------------------------------------------------------------------------- | ------------ | ---------------------------------------------------------------------------------------------------- |
| `ExecutionGraph::worktree_settled`                                                             | `ag-session` | Whether the owner succeeded and no node of the worktree waits or runs                                |
| `NodePublishCheck`                                                                             | `ag-session` | The first wait or problem, in stages: the forge, the remote, consent, worktree, base                 |
| `NodePublishStep::next`, `NodePushNext::after_remote_read`                                     | `ag-session` | The next step from the record, the local head, a push, and the remote's head                         |
| `NodePullRequestText::compose`                                                                 | `ag-session` | The title and body: host lines, then the cleaned commit message                                      |
| `GitClient::push_commit_with_lease`, `remote_refusal`, `remote_branch_head`, `is_ancestor`     | `ag-git`     | One exact commit pushed against an explicit expected value, and which remotes qualify                |
| `GitClient::read_commit_range`, `fetch_branch_tip`, `object_store_refusal`, `tracks_lfs_files` | `ag-git`     | A worktree's history as a push would send it, the target branch's tip, the object store, and LFS use |
| `AppServices::check_node_publishing`                                                           | `agentty`    | Runs the stages for one session in the background, keeps what it found in memory, and pushes         |

`NodePublishCheck` goes through its stages in one order, each reached only through the
one before: an admitted forge (GitHub only in this version), a remote Git pushes to,
consent for that remote and repository, the worktree, and its base. A host stops at the
first stage that holds a worktree back, so on a remote Agentty cannot publish to it
never reads or asks for consent. `AppServices::check_node_publishing` runs after a
dispatch pass settles nodes of a graph with a worktree of its own, and at startup,
reading the remote's configuration first, then the decision, then each worktree under
its Env gate for reading, in its own folder. A worktree found ready keeps the base and
head it was read at, and a later run does not read that history again while both are the
same.

The worktree is publishable once it is ready and settled, clean, on its own branch, and
holds commits whose messages, from its base commit on, are all in their cleaned form,
whoever made them. Its base must be the session's base branch, the published session
branch holding its base commit, or a worktree whose pull request is open on its pushed
commit; one closed, merged, or pushed again stops it. A new intent is never begun over
one not yet resolved against the remote, so a push the host made but did not record is
never read as someone else's.

`GitClient::read_commit_range` reads a worktree's history from its base commit to its
branch's head by their IDs, as the objects a push would send: the host hashes each
commit and requires it to match its ID, and every parent to be in the range or the base.
A commit whose headers are not those Git writes, or whose message is empty, holds a NUL
byte, or is not UTF-8, is unclean. A range of more than `MAX_RANGE_COMMITS` (1,000)
commits, a commit larger than `MAX_COMMIT_BYTES` (64 KiB), or history reaching below the
base another way waits with its own wording.

`clean_forge_title` removes hidden characters and breaks mentions and issue references,
keeping a title's markup as plain text; `clean_forge_markdown` also breaks or escapes
markup that could hide text.

## Push

A worktree found publishable is pushed in the same hold of its gate, once the session's
stages, read again, still allow it at the address the worktree was compared with.

- A record already on the worktree's head reaches no remote.
- Otherwise its head must store no file through LFS (`tracks_lfs_files`, by the
  attributes of the commit pushed), and the branch its pull request targets must be on
  the remote with a tip that reaches its base commit through objects the host hashed: an
  absent branch or one too far ahead waits, and a tip that does not reach the base is a
  problem.
- Its intent is then recorded, resolved against the remote branch, and pushed by ID
  under the lease of the last push.
- A problem is stored on the latest unfinished generation, a rejection with the remote's
  own lines, and the same head is not pushed again after a rejection or after its branch
  was found holding someone else's commit.
- The push and its reads name the worktree's own address, which must be the session's,
  run no hook, and fix their own options; what the push publishes, such as workflow
  files, can still run on the forge.

## Isolated Git

`push_commit_with_lease`, `remote_branch_head`, and `fetch_branch_tip` run in a
host-owned empty bare repository that names the address literally and uses the
repository's objects, so nothing the repository configures takes part, such as a
credential helper, a proxy, an address rewrite, or a remote helper; the user's global
and system configuration still apply.

- They speak only HTTPS, SSH, and local paths, and no user name or token the address
  carries reaches an error.
- Their objects come from the session's recorded Git directory. Git still follows a link
  at `objects` or `objects/info` and reads alternate object directories, which the host
  trusts none of, so they refuse a store with any of those, and `object_store_refusal`
  names it for the check, as it does a worktree whose common Git directory is not the
  recorded one. No alternate directory from the host's environment reaches them.
- `remote_refusal` refuses a remote that is missing, a mirror, has several addresses,
  pushes elsewhere, names a remote helper, or is at another kind of address.

See [Execution Graphs](@/docs/architecture/execution-graphs.md#standalone-worktrees) for
why pushes name the exact remote value and run outside the repository's configuration.
[Graph Machinery](@/docs/core-components/component-map.md#graph-machinery) shows how the
graph components fit together.
