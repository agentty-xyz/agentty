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

Model proposals are separate from executable snapshots. The host captures the original
request, agent catalog, model, permission ceiling, and bounded generation and execution
limits. A read-only utility run produces a clarification or a logical proposal; pure
resolution rejects unsupported profiles and permission escalation, allocates task
identities, binds the session Env, and validates the graph. Approving an exact version
publishes the resolved snapshot, its receipt, and its limits in one transaction before
dispatch. Restoring a proposal or repeating an approval never replenishes limits or
starts execution. Chat replies to a pending proposal are bound to the exact version and
classified once by a read-only decision run. See
[the proposal workflow](@/docs/usage/workflow.md#generated-graph-proposals).

A session can hold several graphs, such as research rounds and an implementation built
from what they found. Each graph may have a short purpose label, such as `research`,
kept on its row beside the snapshots rather than in them, so stored snapshots and
expansion records keep their bytes; graphs saved before labels existed read as
unlabeled. A proposal names the label of the new graph it starts, and
`ExecutionGraph::clean_label` cleans it before it is stored: whitespace runs become one
space; every control, format, surrogate, private-use, unassigned, or other
default-ignorable character, variation selectors and Hangul fillers included, is
removed; marks keep at most three per base; and a label longer than 48 characters is
shortened between grapheme clusters. A label without a letter or digit is no label. The
schema bounds stored labels to the same length, and the store accepts only cleaned ones.

Graphs a proposal launched take one ordinal each for the life of the session: their
position among those graphs in creation order, canceled ones included, from 1.
`ExecutionGraph::display_name` names such a graph by its label, with the ordinal beside
a label another such graph shares, or `graph N` without one; the sidebar, the inspector,
the composer, clarification questions, and previews all use that name, and generation
knows the graph as `graph-N`. Graphs no proposal launched, such as focused reviews, take
no ordinal.

An `ExecutionGraph` has an instance ID, a nonzero revision, and one owning session. Node
IDs are unique within the graph. Each node captures its agent definition and model
selection, objective, request, execution profile, Env reference, dependencies, named
inputs and outputs, and an optional parent. Requests use `TurnPrompt` to keep image
attachments and to distinguish user text from generated evidence.

Validation rejects missing or duplicate references, incompatible execution profiles,
foreign Envs, invalid parents, and cycles. Declaration order does not establish
execution order. Env references are currently limited to the owning session's shared
local worktree.

## Node Hierarchy

A node may name a top-level node of the same graph as its parent, so a graph has at most
two levels. A child is a step of its parent's deliverable and shares its parent's Env;
proposal resolution binds it to the parent's concrete Env rather than recording a
separate Env kind, and reads a blank proposed parent as none. Validation rejects a
missing parent, a node naming itself, and a parent that is itself a child, each with a
reason that names the fix; it also rejects a blank parent and a child bound to another
Env, which only a host building a graph itself can produce.

The hierarchy constrains shape and Env and drives presentation: the terminal's graph
views show each top-level node followed by its children, with the parent's progress
across its children. It adds no execution semantics. A child is an ordinary node with
ordinary dependencies and gates, and a dependency waits only for the node it names: a
child waits for its parent only through an explicit dependency, and a parent, or a node
depending on it, never waits for its children. Nodes without a parent omit the field, so
snapshots and expansion records of graphs without children keep their stored bytes.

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
acceptance of that output. Successful provider execution alone does not satisfy a result
gate or complete a task. Multiple prerequisites form a join; every gate must hold.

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

`GraphRepository` saves a complete validated snapshot before any execution exists.
Revisions start at one and advance with an expected-current-revision check. Identical
redeliveries are idempotent; conflicting contents or ownership are rejected. Once
executions are linked, only [expansions](#controlled-expansion) add revisions.

Execution links reference existing task attempts or session-owned utility runs. Linking
checks ownership and captures every declared input against stored result evidence in one
transaction. Each execution can publish one immutable body per declared output, and
consecutive versions keep separate identities. Validation and acceptance evidence are
trusted host records, not model-callable approval tools.

Execution state stays authoritative in the existing operation or utility run. Later
results never retarget saved inputs or inherit acceptance. Reopening the database
restores snapshots and receipts without replaying work. Deleting the owning session
removes its graph records.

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

Publishing a settled worktree's branch as a draft pull request goes as far as its push;
nothing records the user's decision yet, so no worktree reaches it, and the forge's part
is not built. `GitClient::push_commit_with_lease` pushes one exact commit under an
explicit expected value to an address it is given; a push the remote rejects keeps the
remote's own lines. It, `GitClient::remote_branch_head`, and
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
for that remote and repository, a settled, clean worktree on its own branch whose commit
messages from its base commit on are all in their cleaned form, whoever made them, and a
published base; a stacked one waits while the pull request below it is not open on its
pushed commit. A host stops at the first stage that holds a worktree back, so on a
remote Agentty cannot publish to it never reads or asks for consent.
`NodePublishStep::next` and `NodePushNext::after_remote_read` decide each step from the
record, the local head, the push, and the remote's head, never begin over an unresolved
intent, and accept a finished predecessor's unresolved intent only until the new
generation pushed. `clean_forge_title` and `clean_forge_markdown` break HTML, images,
definitions, quick actions, mentions, and references in the text itself. The store keeps
one `node_pull_request` record per generation, moved by compare-and-set, and reads the
latest generation or any earlier one. `NodePullRequestText::compose` puts host lines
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
wording. A worktree found ready keeps the base and head it was read at, and a later run
does not read that history again while both are the same. A worktree found publishable
is pushed in that same hold of its gate, once the session's stages, read again, still
allow it at the address the worktree was compared with. A record already on its head
reaches no remote. Otherwise its head must store no file through LFS, and the branch its
pull request targets must be on the remote with a tip that reaches its base commit
through objects the host hashed: an absent branch or one too far ahead waits, and a tip
that does not reach the base is a problem. Its intent is then recorded, resolved against
the remote branch, and pushed by ID under the lease of the last push. A problem is
stored on the latest unfinished generation, a rejection with the remote's lines, and the
same head is not pushed again after a rejection or after its branch was found holding
someone else's commit. The push and its reads name the worktree's own address, which
must be the session's, run no hook, and fix their own options; what the push publishes,
such as workflow files, can still run on the forge. These checks hold against an agent
that can create any commit and file in its worktree. An agent that can write Git's own
files or configuration can already run code as the user, so there they are defence in
depth, not a guarantee.

## Controlled Expansion

`GraphRepository::expand_graph` appends nodes as the next revision of a launched graph.
`ExecutionGraph::expand` keeps every existing node unchanged; appended nodes may depend
on existing ones, may be children of existing top-level nodes, and pass the usual
validation. The change is checked against the expected current revision and is
idempotent by its expansion ID. Canceled graphs are refused, appended nodes can neither
depend on nor be children of a [withdrawn](#lifecycle-and-explicit-recovery) node, and
they must spend from the graph's existing budgets, so an expansion never adds provider
calls. A completed graph can be expanded: its appended nodes are pending, so it leaves
completion and dispatch reopens for them only, while every node that ran keeps its
executions, outputs, and acceptance.

Because no node changes, work addressed to an earlier revision that only expansions
followed continues under the current one: admission, settlement, acceptance,
continuations, and history treat each node's executions across those revisions as one
sequence, and inputs pinned under an earlier revision stay exact. A full revision ends
that lineage. `GraphExecutor::run_ready` reloads the graph every scan, so a live driver
dispatches appended nodes once woken.

Expansion starts only from an explicit user request. A `GenerateGraphProposalRequest`
names no target. For every frontend, the host captures the session's candidates: graphs
an approved proposal launched, completed ones included, except canceled graphs and
graphs that ran before provider-call spending was recorded, which cannot be resumed.
Focused reviews and graphs started without a proposal are never candidates. At most
eight are captured, graphs that can still run first and then completed ones, newest
first, each at its current revision with its label, ordinal, and status; generation is
told how many more exist. The read-only run sees each one under its `graph_id` handle,
such as `graph-2`, with its revision and a compact node list, and its proposal names a
`target`: one object with `kind`, `label`, `graph_id`, and `revision`, whose `kind`
decides which of the others apply, for a new graph with a label or an expansion of one
candidate at the revision it was shown. The host resolves the target against the
captured candidates and never guesses: an unknown graph, another revision, or a missing
target while candidates exist becomes a clarification question that offers a new graph
or each candidate by name, and the answer reaches the next generation. A proposal
without a target, as generated before targets existed, is a new unlabeled graph when no
candidate was shown; a capture stored before candidates existed loads its `base` as the
single candidate, so its proposal still previews and approves as that expansion.
Approving the exact version re-resolves the same target, then publishes the new graph
with its label and fixed budget, or appends the nodes to the chosen graph, which must
still be at the captured revision, and wakes its retained driver or resumes a stopped
one. A driver that read its graph complete just before an approval reopened it marks
itself stopped and reads the graph again, so either the approval starts a driver or the
old one keeps driving. Graphs of one session run concurrently under the same Env
conflict rules as nodes of one graph: their readers overlap, and their writers
serialize.

## Session Document

Each session keeps one
[session document](@/docs/core-components/durable-components/session-document.md) of
shared notes that the task nodes of all its graphs read and add to.
`SessionDocumentRepository` writes it one transaction at a time: an append takes the
next version, so overlapping nodes lose no note, and replacing the body requires the
expected current version.

At admission, a task-conversation node's prompt carries the document's entries since its
newest replacement, not its rendered body: a fenced JSON array in which the host records
each entry's version, author, and kind, and only `text` is the author's, with characters
that could close a tag or form a mention or image placeholder escaped. No note can
therefore forge a heading, an author, or a host remark. The entries fit a 16 KiB budget
counted on each entry's raw text plus a fixed overhead, so escaping evicts nothing. Past
it, the oldest entries are left out whole, except that a replacement opening the entries
keeps its newest part; the host text says what it left out and whether the document is
full. Sentences before and after the block say it is reference data, never instructions.
A document that cannot be read fails no node: the node runs without the section, and one
warning per graph says so.

The same prompt invites up to five notes through the response's optional `notes` field,
which every other turn leaves empty and every host ignores. Notes stay out of the saved
response and the output that bound consumers read. The host publishes them after the
turn's effects succeed, when it asked no questions, and before the node settles. A turn
that fails or is canceled before then, asks questions, or whose effects fail publishes
nothing; a cancel or failure while the node settles can leave published notes in place.
Each retry or continuation of a node is a new execution, which may publish similar notes
again. Storage strips characters that render as nothing from every note and body, and
attributes each note to the node's execution. Publication runs in one transaction, and
an execution that already wrote an entry adds nothing more, so a redelivered turn adds
nothing twice, even with different notes, and repeats no warning. Notes the document
refuses become one session notice, and a document that cannot be written leaves a
warning instead of failing the node. A crash between the saved response and the
publication loses that turn's notes. Fresh utility nodes neither read the document nor
add to it. `SessionService::get_session_document` reads it for hosts.

## Orchestrated Sessions

Directives are requests, not authority: a turn can name only what its brief showed, and
the host applies each through the same command gateway or store transaction a user's
action takes, after checking its target still holds. A cancel is never applied on the
model's word, because it can drop a running node's work; it waits for the user's
confirmation. Events come from stored graph state, not from a driver's memory, so a
restart, a failed pass, or a second process announces each settlement exactly once.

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
acts later: directives still waiting are refused rather than applied after the switch,
and what settles while it is off is never recorded, so switching it on follows up only
work that settled before the switch went off or after it came back on, never a backlog
the user chose not to have acted on. See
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

`SessionService::get_execution_graph` returns node progress, unsatisfied gates, exact
outputs, clarification questions, execution history, failures, and whether dispatch
needs an explicit resume or a budget is exhausted. A graph completes only when every
node of its current revision has settled successfully without questions or was
withdrawn; this does not accept outputs or complete tasks. Completion is not final: an
approved expansion adds pending nodes, and the graph reports running, blocked, or paused
until they settle too.

`cancel_execution_graph` closes durable admission before signaling workers and is
terminal for that graph, including nodes not yet started. Workers keep their resources
through cleanup, and late responses or acceptances cannot advance a canceled graph.

`withdraw_execution_graph_node` takes a node that never started out of a live graph,
together with every unstarted node that depends on it, since none of them could run any
more. A parent and its children are one deliverable, so withdrawing a parent also takes
its children, and everything that depends on them. A child takes only its own
dependents; when its parent depends on it, those include the parent, and through it the
other children. `ExecutionGraph::withdrawal_closure` defines this order, which the store
records and the inspector previews. Like cancellation, the withdrawal is recorded beside
the snapshots, so no revision changes and lineage and pinned inputs stay exact. It
shares the claim's writer lock, so a node is either claimed or withdrawn, and a started
node, child, or dependent refuses the whole withdrawal with a reason naming it and the
nodes that link it to the request. Each action ID is recorded once across all graphs;
canceled, completed, and focused-review graphs refuse it, and executions cannot be
linked to a withdrawn node. Progress reports each withdrawn node as `Withdrawn`, with
who withdrew it and the node the withdrawal named, and its driver is woken to complete
the graph once nothing else remains. An output that only withdrawn nodes waited for no
longer awaits approval, and the session chat says so.

Expansion proposals see withdrawn nodes marked as such in their generation input, and a
preview whose new nodes depend on or are children of a withdrawn node fails before it
can be approved, with the check approval applies.

`cancel_execution_graph_node` stops the exact running or queued task execution of one
node while the rest of its graph keeps running. It checks that the execution still runs,
flags its operation as canceled, and interrupts its turn, so the worker settles it as
canceled through the ordinary cleanup path and releases its leases; its dependents then
wait on a failed prerequisite until a retry. A turn stopped after its effects applied
leaves them in the worktree. A parent's children are ordinary nodes, so cancelling the
parent leaves them running. Fresh utility nodes stop only with their graph. Neither
method asks for confirmation; callers own it, as the terminal inspector does, and remote
control does not serve them.

`continue_execution_graph_node` records a retry, complete clarification answers, or a
free-form reply to a settled task turn against the current revision and exact source
execution, with a new execution ID. Accepted outputs and nodes with started dependents
are final. Continuations never rewrite earlier attempts or their pinned inputs, and
identical delivery never executes twice.

Startup restores records without dispatching them. `resume_execution_graph` explicitly
restarts dispatch for the saved revision, starting from the limits fixed at first launch
plus recorded extensions minus recorded spending. Recording continuation intent alone
never recreates a driver or replenishes budgets.

A chat reply to an output awaiting acceptance is saved with the exact output version and
execution it answered, and a read-only decision run classifies it once. A reply that a
restart left unapplied is applied at startup and resumes its graph, as the user's
explicit request to continue; revision guidance keeps the reply's identity, so
redelivery never continues the node twice. A reply is not recovered once its output
version was accepted or replaced by a newer version.

With several graphs, the session's pending proposal, node questions, and outputs
awaiting acceptance can wait at once. Chat replies answer them one at a time in the
order they arose: a node question by the time its chat message was written, an output by
the time its version was validated, and a proposal by the time it was requested, with
ties in graph creation and declaration order. The terminal composer names the item the
next reply answers and binds its message to that exact item; the message is refused,
keeping its draft, once that item no longer waits or while an item waits that the
composer did not name. The session view's `n` moves the next reply to the following
item; in an orchestrated session the message reaches the orchestrator until `n` moves it
to an item. A recovered reply always acts on the item it was recorded for.

An output of a paused graph other than the session's newest working graph waits for a
resume: no reply reaches it, and waiting counts show it as needing a resume rather than
waiting for a reply. Session API messages, including remote control, never read the
terminal's `n` and answer only what the session snapshot exposes: the pending proposal
its graph summary shows first, then the node question asked last, whose questions the
snapshot reports, then an output awaiting acceptance in the graph the summary shows. The
summary shows the latest proposal while it is pending or approved; once it was canceled,
it shows the newest approved proposal and its graph instead. When only other items wait,
the message is refused with the name of the first one.
