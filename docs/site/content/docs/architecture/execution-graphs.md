+++
title = "Execution Graphs"
description = "Validated graph snapshots, durable results, and exact handoffs."
weight = 8
+++

`ag-session` provides pure contracts for static execution graphs. `ag-store` persists
their revisions, execution links, and exact result versions. `ag-worker` provides a
deterministic static executor with atomic storage admission. Agentty adapts writing task
conversations to its serial session workers, read-only task conversations to a lane
beside them, and fresh utilities to the concurrent utility worker. Focused review and
approved `/graph` proposals both run on this executor.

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

Publishing a settled worktree's branch as a draft pull request pushes it and then opens
or adopts its pull request, on GitHub only; nothing records the user's decision yet, so
no worktree reaches it. `GitClient::push_commit_with_lease` pushes one exact commit
under an explicit expected value to an address it is given; a push the remote rejects
keeps the remote's own lines. It, `GitClient::remote_branch_head`, and
`GitClient::fetch_branch_tip` run in a host-owned empty bare repository that names the
address literally and uses the repository's objects, so nothing the repository
configures takes part, such as a credential helper, a proxy, an address rewrite, or a
remote helper; the user's global and system configuration still apply. They speak only
HTTPS, SSH, and local paths, and no user name or token the address carries reaches an
error. Their objects come from the common Git directory the host recorded for the
session (`session.repository_common_dir`) from the project's stored path, never from the
session folder, whose `.git` pointer an agent can redirect: when it makes the first node
worktree, or, for an older session, the first time it checks one, after which the record
stands. A session folder leading to another repository makes no node worktree. Git still
follows a link at `objects` or `objects/info` and reads alternate object directories,
and the host trusts none of them, so they refuse a store with any of those, and
`GitClient::object_store_refusal` names it, or a worktree whose common Git directory is
not the recorded one, for the publishing check. No alternate directory from the host's
environment reaches them. `GitClient::remote_refusal` refuses a remote that is a mirror,
has several addresses, pushes elsewhere, names a remote helper, or is at another kind of
address. `GitClient::tracks_lfs_files` tells, by the attributes of the commit pushed,
whether such a push would leave file content behind. `NodePublishCheck` names the first
condition missing, in stages that go in one order, each reached only through the one
before: an admitted forge (GitHub only in this version), a remote Git pushes to, consent
for that remote and repository and under a commit identity, a settled, clean worktree on
its own branch whose commit messages from its base commit on are all in their cleaned
form and whose commits that identity alone wrote and committed, and a published base; a
stacked one waits while the pull request below it is not open on its pushed commit. A
host stops at the first stage that holds a worktree back, so on a remote Agentty cannot
publish to it never reads or asks for consent. `NodePublishStep::next` and
`NodePushNext::after_remote_read` decide each step from the record, the local head, the
push, and the remote's head, never begin over an unresolved intent, and accept a
finished predecessor's unresolved intent only until the new generation pushed.
`clean_forge_title` and `clean_forge_markdown` break HTML, images, definitions, quick
actions, mentions, references, and CI skip markers in the text itself, and drop a
title's leading draft markers and every code fence's info string. The `forge_text.rs`
header lists the rules and what they leave uncovered. The store keeps one
`node_pull_request` record per generation, moved by compare-and-set, and reads the
latest generation or any earlier one. On the latest generation while it is open, it
keeps what the host last read: draft or not, when, and a summary of its checks; an older
read never replaces a newer one. Each open generation also keeps a follow-up ledger of
fixes started and findings handled, replaced only from the ledger its caller read, so of
two callers only one raises the count. `NodePullRequestText::compose` puts host lines
before the cleaned commit message. After a dispatch pass settles nodes of a graph with a
worktree of its own, and at startup, `AppServices::check_node_publishing` goes through
these stages for the session in a background run and keeps what it found in memory: the
remote's configuration first, then the decision, then each worktree under its Env gate
for reading, in its own folder. A worktree's history is read with
`GitClient::read_commit_range`, from its base commit to its branch's head by their IDs,
as the objects a push would send: the host hashes each commit and requires it to match
its ID, and requires every parent to be in the range or the base, so no commit-graph,
`shallow` file, graft, or replacement can hide a commit. A commit whose headers are not
those Git writes, or whose message is empty, holds a NUL byte, or is not UTF-8, is
unclean; a range of more than `MAX_RANGE_COMMITS` commits, a commit larger than
`MAX_COMMIT_BYTES`, or history reaching below the base another way waits with its own
wording. The decision names the identity (`session_node_publish.commit_name` and
`commit_email`); a decision without one allows nothing. Node commits are written and
committed under it through `GitClient::commit_node_changes`, which an amend resets the
author to, or, before the user decides, under the one the user's global Git
configuration sets (`GitClient::global_commit_identity`), never the repository's, which
an agent can write. A commit another identity wrote or committed waits with a wording
that names it. A worktree found ready keeps the base, head, and identity it was read at,
and a later run does not read that history again while all three are the same. A
worktree found publishable is pushed in that same hold of its gate, once the session's
stages, read again, still allow it at the address and under the identity the worktree
was compared with. A record already on its head reaches no remote. Otherwise its head
must store no file through LFS, and the branch its pull request targets must be on the
remote with a tip that reaches its base commit through objects the host hashed: an
absent branch or one too far ahead waits, and a tip that does not reach the base is a
problem. Its intent is then recorded, resolved against the remote branch, and pushed by
ID under the lease of the last push. A problem is stored on the latest unfinished
generation, a rejection with the remote's lines, and the same head is not pushed again
after a rejection or after its branch was found holding someone else's commit. Once the
branch holds the head, the same hold takes the forge's part. A pushed record looks up
the branch's pull requests in any state, and `NodePullRequestChoice::choose` adopts an
open one into its base, records a merged or closed one as final, never opened again in
that generation, and leaves out the finished ones of earlier generations. With none, the
host opens the draft from `NodePullRequestText::compose` of the head commit's message,
only while the record is still the pushed latest generation on the same commits and the
worktree is ready; a create that fails is followed by exactly one more lookup, which
adopts what it may have opened anyway. A new head of an open record first reads that
pull request: still open, the head is pushed to it in place; merged or closed since,
that is recorded and the next generation opens a new draft. The stored address is one
the forge adapter composes from the remote and the number,
`ForgeRemote::review_request_url` for a created draft, never an address the forge
answered, and an adopted title is cleaned, or the host's own when nothing is left. Each
record transition that applies then hands the reducer one `[Pull Request]` notice
through `AppEvent::SessionWorkflowNoticeWritten`, worded with the forge's own noun and
display identifier, so it is written at most once: a later run never repeats it, and an
exit before the reducer stores it loses it. A stored problem that changed says so once
too. The push and its reads name the worktree's own address, which must be the
session's, run no hook, and fix their own options; what the push publishes, such as
workflow files, can still run on the forge. These checks hold against an agent that can
create any commit and file in its worktree. An agent that can write Git's own files or
configuration can already run code as the user, so there they are defence in depth, not
a guarantee.

The graph inspector reads these records and draws each as a row under its node.
`NodePullRequestLine::of` is a pure projection of one record in the host's words: the
forge's short noun and display identifier, its state, what the host last read of an open
one, and the stored problem, never the forge's title. A worktree without a record, such
as one that still waits for the user's decision, has no line. The row is not a node, so
selection and the node list's scrolling treat it separately. `v` opens the stored
address only when it equals `ForgeRemote::review_request_url` for the repository's
`origin` remote and the stored display identifier; the record is not trusted on its own.

### Pull Request Stacks

`node_stacks` reads which node pull requests form a stack from the graph's shape alone.
It takes a session's members in graph order, each with its base worktree, its pull
request's display identifier, and whether that pull request is open; a worktree listed
again counts only once. A chain starts at a member that is open and has an identifier
whose base is not such a member, and follows the first such dependent in graph order.
Another dependent of the same base keeps the base its pull request opened with. A member
that merged, closed, or has no identifier yet ends the chain below it, and the member
above it starts a new chain. A chain of one is no stack. The same members always give
the same chains, so linking one again repeats the same call.

### Rewording

A cleaner that changed since a node's commits were made leaves messages a forge could
show as a mention or an issue reference. When the publishing check finds one, and only
then, `reword_plan` decides from the messages of the range, oldest first, what to do. A
commit is the host's own when its message ends with Agentty's trailer after a blank
line. From the first unclean commit up, every commit is rebuilt, so every one must be
the host's own: the unclean messages are cleaned, a message that cleans to nothing
becomes `Update node` with the start of the worktree's id, and the rest keep their
messages. An unclean commit that is not the host's own, or one that is not above the
first unclean commit, makes the plan foreign and the worktree waits with
`ForeignUncleanCommit`.

`GitClient::reword_commits` rebuilds the commits from objects the host hashed, copying
each tree, author, and committer line, changing only the parent and the message, and
dropping a signature; commits below the first change keep their IDs. It moves the branch
with one compare-and-set `update-ref`, so a crash or a concurrent writer leaves the old
head or the new one, and a branch that moved since the head was read stays as it is. A
merge commit, a root commit, odd headers, a head the base already holds, or a range
larger than the host reads are refused, and the worktree waits with
`UnrewordableCommitHistory`; the whole range is checked, so a merge below the first
unclean commit refuses too. The checkout keeps the same trees, so a worktree on the
branch stays clean.

The host takes the worktree's Env gate for writing, reads again that the worktree is
settled, clean, and on its own branch with no restack stored, and that its object store
is still the one recorded. It rewords only when the pull request is not merged or
closed, which would begin another generation for finished work, and no other worktree
built on the branch lacks a pull request, since a restack moves only branches that have
one; the worktree waits with `UncleanCommitMessage` or `UncleanCommitUnderDependents`.
Then it rewords, writes one notice for the new head, and gives the gate up; the check
then reads the worktree once more and goes on from the new head. A branch already pushed
goes out as it does after any new head, under the lease of the commit pushed before, so
its pull request stays, and a branch built on it restacks onto the new head. A second
run finds every message clean and changes nothing. A commit written while the project
leaves out the trailer is not the host's own, so an unclean message in it waits with
`ForeignUncleanCommit`.

### Restacking

`plan_restacks` decides which node branches move onto a new base, from facts the host
reads in bottom-up order. A branch moves only while it is settled: no node runs there,
nothing is uncommitted, no restack of it is stored, its pull request has not merged, and
it holds exactly the commit last pushed, so a commit the user added locally is never
rebased. A branch built on a node moves onto that node's pushed commit once it differs
from its base commit, or, once that node's pull request merged, onto the fetched tip of
the branch it merged into. A branch built on a repository branch moves onto its remote
tip only while the forge reports a conflict, never when it is only behind, and never
while that branch is not on the remote. Restacks go bottom up: a node that moves or has
a stored restack holds everything built on it until a later plan. `recover_restack` ends
a restack a crash interrupted: a rebase under way is abandoned, a branch whose history
reaches the new base finishes, one still on its old head is abandoned, and anything else
is stuck and left for the user.

### Checks Follow-up

`plan_node_follow_up` chooses what the host does about a node's pull request from the
forge's report, the generation's follow-up ledger, and what the host knows of its own
side. It acts only while the worktree branch, the pushed commit, and the forge's head
are one commit, and never about review threads. Conflicts, failed checks, and reruns
follow a watched review request: each result is attempted once per head commit, checks a
fix left failing are rerun once if the forge can, and then left to the user, but not
while a fixer of the node has not settled. A conflict is ignored while the node's branch
or its base is missing from the remote, so it does not hold the checks back. Failed
checks start a fix while fewer than three fixers ran, the worktree exists, and the graph
is not canceled or paused and has room for a node; otherwise one notice says no fixer
can be added. The returned ledger counts the fix and remembers the keys; the host stores
it once the action started. `fixer_node` builds the fixer, a child of the node that owns
the worktree, named `fix-<worktree>-<generation>-<attempt>`, which waits for its owner
alone. It refuses a fixer the graph already holds, so one started before a crash is not
added twice, and an identity another owner's node uses.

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
acts later, and what settles while it is off is never recorded, so switching it on
follows up only events already recorded, work that settles after it came back on, and
work still running then, never what settled while it was off. See
[automatic turns](@/docs/core-components/execution-components/orchestrator.md#automatic-turns),
[Orchestrator](@/docs/core-components/execution-components/orchestrator.md), and
[Session Orchestration](@/docs/core-components/durable-components/session-orchestration.md).

## Focused Review Graph

Each focused-review generation launches its own static graph. Optional history
summarization runs first. The captured diff is split into one node per fragment without
provider calls; a cross-file node joins every fragment's validated review, and a
consolidation node joins both phases through exact pinned inputs. Every node is a
`BackgroundRead` fresh utility, so reviews overlap ordinary session work and
conflict-free sync.

Fragment nodes run in bounded waves, the executor's wave limit, with a shared cap on
concurrent provider calls. A failure drains running peers and stops later waves;
completed findings remain in the partial review. The review deadline bounds provider
calls and waits, and cancelling the graph or cleaning up the session cancels running
calls. Fragment text stays with the host, not the snapshot. Retries start a new graph
and reuse successful calls through review checkpoints.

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
