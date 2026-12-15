+++
title = "Execution Graphs"
description = "Why execution graphs are validated snapshots with atomic admission, exact handoffs, and explicit recovery."
weight = 8
+++

This page keeps the design reasons and invariants behind execution graphs, and the gate,
handoff, and focused-review contracts that have no component page of their own. The
other facts live on the component pages that
[Graph Machinery](@/docs/core-components/component-map.md#graph-machinery) lists, the
crate split in the [Module Map](@/docs/architecture/module-map.md), and what the user
sees in [the proposal workflow](@/docs/usage/workflow.md#generated-graph-proposals).

## Graph and Node Identity

Model proposals are separate from executable snapshots, so a model only describes work
and the host decides what runs: resolution, not the model, binds identities, Envs, and
permissions, and only the approval of an exact version launches anything. A graph's
label is kept beside its snapshots rather than in them, so labeling never changes stored
bytes. Requests use `TurnPrompt` to keep image attachments and separate user text from
generated evidence. See
[Graph Proposals and Replies](@/docs/core-components/execution-components/graph-proposals.md)
and
[Execution Graph](@/docs/core-components/durable-components/execution-graph.md#identity).

## Node Hierarchy

The two-level hierarchy constrains shape and Env and drives presentation, such as a
parent's progress across its children, but adds no execution semantics: a child is an
ordinary node, and a dependency waits only for the node it names. Keeping ordering in
explicit dependencies means one rule decides when any node may start. Nodes without a
parent omit the field, so snapshots of graphs without children keep their stored bytes.

## Execution Requirements

Each node states its workspace access because the host cannot infer what a turn will
touch: readers share an Env so independent reading overlaps, `BackgroundRead` lets a
review observe a changing workspace instead of waiting for session work, and
`ExclusiveWrite` keeps edits from interleaving. A node's execution stays an existing
task attempt or utility run, so graphs add no second execution status to reconcile, and
all model work follows the
[execution boundary](@/docs/core-components/execution-components/execution-boundary.md).
See
[Graph Resources](@/docs/core-components/execution-components/graph-resources.md#workspace-access)
for the rules.

## Gates and Exact Handoffs

Dependencies require settled, question-free execution, a validated named output, or user
acceptance of that output. Multiple prerequisites form a join; every gate must hold.

A `GraphInputBinding` names its producer and output and must have a matching validation
or acceptance dependency. Each named output is a complete response under the node's
protocol schema; field projections are not supported. At admission,
`ExecutionGraph::bind_input` resolves an immutable reference to the exact graph
revision, node, producing execution, output, and version. Redelivery keeps that
reference instead of querying the latest result again.

`Produced`, `Validated`, and `Accepted` describe host-attested output state, separate
from execution status. Validation requires successful settlement with no pending
questions; acceptance selects that exact validated version.

## Durable Snapshots and Evidence

`GraphRepository` saves a complete validated snapshot before any execution exists, and
revisions advance only with an expected-current-revision check. Validation and
acceptance evidence are trusted host records, not tools a model can call, so no model
output approves itself. Execution state stays in the existing operation or utility run,
and later results never retarget saved inputs or inherit acceptance.

## Static Dispatch

Admission is one store transaction that rechecks the revision, gates, conflicting work
in the node's Env, and exact inputs, and creates the execution: any gap between checking
and recording would let two drivers, or a driver and a withdrawal, both act on one node.
A competing or repeated admission returns the original receipt, also after a restart.
Nothing replays on its own, because a run that may have started may already have applied
effects; an explicit retry creates a new execution. The executor passes the node's Env
location through without inspecting it, so a new kind of Env changes the resolver, the
store, and the runners, never the executor. See
[Graph Executor](@/docs/core-components/execution-components/graph-executor.md) for each
step and lane.

## Resource Limits

A writer's claim checks the worktree count in the store, then free disk on the host,
then a writer slot. The count is exact only inside the claim transaction, and a node
that waits for a worktree or for room must not hold a slot or a place in the writer
queue, where it would hold back other sessions' writers. A refusal deletes nothing;
freeing space is the user's choice. See
[Graph Resources](@/docs/core-components/execution-components/graph-resources.md).

## Standalone Worktrees

A writer may work in a task worktree of its own instead of the session worktree, so
writers whose work belongs on separate branches run side by side instead of in turn. The
worktree's identifier is a hash of the graph and node identities, so resolving a
proposal again at approval binds the same worktree and no model- or user-written text
reaches a branch or directory name. Its branch holds one evolving commit against a base
commit fixed at creation, so a retry starts from the same commit, and a base branch
another worktree started from may later move past the commit it recorded. Removal reads
what a worktree holds before it changes anything and drops uncommitted changes or
commits only for a reason that says so, such as the user's confirmed cancel or discard,
because nothing else records whether that work was wanted. See
[Task Worktree](@/docs/core-components/durable-components/task-worktree.md) for the
record, its base rule, and each removal reason.

Publishing a settled worktree's branch as a draft pull request is the host's work, not a
model's: it pushes the branch, opens or adopts the pull request, restacks the branches
of a stack when one moves, and follows up on the checks. A push names the exact remote
value it expects rather than a bare `--force-with-lease`, whose expectation is the
remote-tracking ref a background `git fetch` moves, so a push never overwrites work it
did not see. Pushes and their remote reads run outside the repository's own
configuration, because an agent can write it: a credential helper, proxy, address
rewrite, or remote helper it set would otherwise run as the user or send the push
elsewhere. For the same reason the host reads objects only from the Git directory it
recorded for the session, never through the session folder's `.git` pointer, hashes
every commit it would publish itself instead of trusting a commit-graph, `shallow` file,
graft, or replacement, and publishes only commits that the identity the user allowed
wrote and committed, since an agent can write the repository's own identity. These
checks hold against an agent that can create any commit and file in its worktree. An
agent that can write Git's own files or configuration can already run code as the user,
so there they are defence in depth, not a guarantee.

A branch is restacked only while it is settled and holds exactly the commit last pushed,
so work the user added is never rebased, and bottom up, so each branch moves onto a base
that has already moved. Only commits the host wrote are reworded, from objects it hashed
itself and moved in one compare-and-set, so rewording never rewrites work the user or an
agent added. A rebase that conflicts is abandoned and not tried again onto the same
commit, because another try meets the same conflict. The host follows up on a pull
request's checks only while its branch, its pushed commit, and the forge's head are one
commit, attempts each result once per head commit, and caps the fixers it starts for
each generation of a pull request, so unattended fixing stays bounded. See
[Node Pull Request](@/docs/core-components/durable-components/node-pull-request.md) for
the records, checks, push, stacks, restacks, and follow-up that rest on it.

## Controlled Expansion

Because no node changes, work addressed to an earlier revision that only expansions
followed continues under the current one: admission, settlement, acceptance,
continuations, and history treat each node's executions across those revisions as one
sequence, and inputs pinned under an earlier revision stay exact. A full revision ends
that lineage. `GraphExecutor::run_ready` reloads the graph every scan, so a live driver
dispatches appended nodes once woken.

An expansion names its target graph and revision, and the host resolves it only against
what it showed, never guessing, so an expansion lands on the revision the user or chat
saw; see
[Graph Proposals and Replies](@/docs/core-components/execution-components/graph-proposals.md#generation).

## Session Document

Nodes read the
[session document's](@/docs/core-components/durable-components/session-document.md)
entries as host-framed data rather than its rendered body, so no note can forge a
heading, an author, or a host remark, and the prompt marks them as reference data, never
instructions. Notes publish only after a turn's effects succeed, so a failed turn shares
nothing it did not finish.

## Orchestrated Sessions

Directives are requests, not authority: a turn can name only what its brief showed, and
the host applies each through the same command gateway or store transaction a user's
action takes, after checking its target still holds. A cancel is never applied on the
model's word, because it can drop a running node's work; it waits for the user's
confirmation. Events come from stored graph state, not from a driver's memory, so a
restart, a failed pass, or a second process announces each settlement exactly once.

A node whose branch has a recorded pull request shows it in the brief as the host's own
line, such as `PR #12 draft`, cut to 120 characters, with what the host last read and
the problem that holds it; it never carries the forge's title. The turn can say where
the pull request stands but has no directive that merges, closes, or publishes one.

A settlement may start a turn without the user once the session is quiescent, so settled
work moves on while nobody watches. Such a turn can only direct graphs: it runs
read-only and offline, and its prompt is host text, so node output reaches it only as
escaped brief data. Unattended provider calls stay bounded by each turn's attempt
budget, by a cap on counted automatic turns per message the user writes, and by the
calls each claim takes from the session's pool, which only the user raises. Only recent
events start one, so a session left alone, such as one the first start after an upgrade
finds, starts no turn nobody asked for.

The user can switch a session's orchestrator off and on again, because once a chat
orchestrates nothing else would take that back. Off means nothing the model asked for
acts later and what settles meanwhile is never recorded, so switching it on again
follows up what was recorded before and what settles afterwards, never what settled
while it was off. See
[automatic turns](@/docs/core-components/execution-components/orchestrator.md#automatic-turns),
[Orchestrator](@/docs/core-components/execution-components/orchestrator.md), and
[Session Orchestration](@/docs/core-components/durable-components/session-orchestration.md).

## Focused Review Graph

Each focused-review generation launches its own static graph. Optional history
summarization runs first. The captured diff is split into one node per fragment without
provider calls; a cross-file node joins every fragment's validated review, and a
consolidation node joins both phases through exact pinned inputs. The cross-file node
sends a separate pass only when discovery completed several batches. When the whole diff
fits one fragment with the cross-file guidance, its discovery prompt carries that
guidance instead while the fragment is sent whole, and the cross-file node settles empty
without a provider request. Parts that a provider limit splits off that fragment get the
plain discovery prompt and the separate pass. When that single batch reports no
candidate finding, consolidation also sends no provider request and keeps discovery's
project impact. Every node is a `BackgroundRead` fresh utility, so reviews overlap
ordinary session work and conflict-free sync.

Fragment nodes run in bounded waves, the executor's wave limit, with a shared cap on
concurrent provider calls. A failure drains running peers and stops later waves;
completed findings remain in the partial review. The review deadline bounds provider
calls and waits, and cancelling the graph or cleaning up the session cancels running
calls. Fragment text stays with the host, not the snapshot. Retries start a new graph
and reuse successful calls through review checkpoints.

Every phase sends the shared review prompt first, with its policy, criteria, history,
and review content, and puts its own instruction after it; a single-batch discovery
prompt ends with the cross-file guidance. The cross-file pass puts its shared cross-file
overview in a fenced section after the diff, not in the history, so the history it
condenses for a provider limit is written back and the reduce pass reuses it. The reduce
pass sends candidate findings in place of the diff, so it shares the prompt up to the
diff section. When the whole diff, with its full history and the changed files' current
worktree text, still fits one fragment, the discovery prompt and its reduction also
carry that text before the diff, so a pass need not read those files before it starts.
Files are read only into the room the prompt leaves: at most 16 KiB each and 24 KiB
together; deleted, binary, non-UTF-8, symbolic-link, lock, and generated files, and
files outside the worktree, are left out. A provider size rejection drops the files
before history is condensed or the fragment split, and the reduction then leaves them
out too. Parts split off, the cross-file pass, and the reduction of several batches
never carry them. Providers that cache the longest matching token prefix can then read
that shared part instead of processing it again. Each request carries that shared part,
the changed files' text included, apart from its own review content and instruction
(`OneShotRequest::instruction`). The native harness sends the two as separate content
blocks and, on Anthropic, marks a cache breakpoint after the shared one, because that
cache matches only at marked block boundaries; later passes of the same review read it.
Backends that take one prompt string receive the two joined by a blank line, byte for
byte the whole prompt.

## Lifecycle and Explicit Recovery

Startup restores records without dispatching them, because a node whose turn may have
started could repeat its effects; only `resume_execution_graph`, an approved expansion,
or a saved chat reply restarts dispatch, and recording continuation intent alone never
recreates a driver or replenishes budgets. Cancellation, withdrawal, and continuation
are records beside the snapshots, so lineage and pinned inputs stay exact; withdrawal
shares the claim's writer lock, so a node is either claimed or withdrawn. See
[Execution Graph](@/docs/core-components/durable-components/execution-graph.md#guarantees)
for each control's rules.

A chat reply is bound to the exact item it answers and saved before it acts, so a reply
a restart left unapplied acts at startup on the item it was recorded for, as the user's
explicit request to continue, and never on whatever waits next. Replies answer waiting
items one at a time in the order they arose, so a message never lands on an item the
user was not shown; see
[Graph Proposals and Replies](@/docs/core-components/execution-components/graph-proposals.md#reply-order).
