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

`GraphContext::TaskConversation` reserves a distinct task per node; its attempts keep
that task's isolated history and use existing task-attempt operations.
`GraphContext::Fresh` starts an independent utility context per run and uses the
existing utility-run record. Neither path adds an execution status. Each running node
holds a session-status lease, so the session shows `InProgress` until the dispatch pass
that ran it settles; the lease's recovery operation never blocks graph claims.

Workspace access is explicit:

- `SharedRead` is read-only; multiple readers may share an Env.
- `BackgroundRead` is a read-only fresh utility that may also overlap ordinary session
  work, such as turns and sync, but never graph writers. Use it only when observing a
  changing workspace is acceptable.
- `ExclusiveWrite` serializes against every other operation in that Env. It cannot relax
  host permission ceilings, definition restrictions, or worker policy.

These rules apply within one Env; work in different Envs never conflicts. Session work
that is not a graph node, such as chat turns, sync, merges, publication, and session
utilities, holds the session worktree. An operation of kind `orchestrator_turn`, an
orchestrated session's read-only chat turn, is a `SharedRead` reader of the session
worktree instead: readers overlap it, and only a writer there waits for it.

A shared budget ID names a host-owned provider-call budget that covers retries and
protocol repairs. The executor resolves it to one shared counter, reserves the first
provider call before durable admission, and refunds unused reservations. A node with no
available call stays unclaimed. All model work still follows the
[execution boundary](@/docs/core-components/execution-components/execution-boundary.md).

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

`GraphExecutor::run_ready` drains ready nodes in declaration order, running compatible
branches concurrently and reevaluating joins after settlement. `GraphDispatchRepository`
checks the current revision, gates, conflicts in the node's Env, and exact inputs in the
same transaction that creates the operation-backed task attempt or utility run.
Competing admissions return the original receipt without dispatching again, including
after a restart.

The host's `GraphEnvResolver` places each node. After reserving the node's first
provider call, the executor asks the resolver where the node would run, without any
durable effect, and passes that location to the claim; a fresh utility run records it. A
node whose Env cannot be offered stays unclaimed and returns its call until the host
wakes its drivers. A live executor prepares the Env at most once per claim before the
runner starts, and a failed or panicking preparation fails the execution like a runner
error. The executor passes the location through without inspecting it. Agentty's
resolver places every node in its session worktree.

The executor intersects the host ceiling with definition permissions and keeps worker
policy and capacity ceilings. Hosts share one `GraphResources` lease pool with other
work in those Envs, and the database also excludes conflicting active work in the same
Env across graphs. Session adapters publish active ownership before waiting for Env
access, so concurrent sync queues behind the turn. Leases are held through ordered
effects and settlement; each settled node releases its capacity and Env lease and wakes
only the drivers waiting for them. Dropping a driver leaves admitted work owned through
cleanup, and runner panics follow the same durable failure path as returned errors.

Successful settlement saves the complete schema-valid response. Question-free outputs
receive validation evidence; user acceptance and task completion remain separate
actions. `run_ready` scans again whenever one of its admitted nodes settles, after that
node returned its leases, a capacity, writer slot, or Env it waited for frees, or the
host asks through `GraphExecutor::rescan`, so a dependent or a waiting writer starts
while its peers still run; a node task that ended without a claim starts no scan. A call
returns only after a scan that admitted nothing while nothing it admitted still runs and
nothing settled or asked for a rescan during that scan. An executor with a wave limit
instead settles each wave of at most that many nodes before the next. A failure, or a
canceled run scope, starts nothing more: the executor leaves the writer queue, and the
call returns once every admitted node settled, the first failure included.
`GraphExecutor::run_ready_pass` returns the receipts with that failure.

The driver follows a running call, which lasts as long as its longest turn. It forwards
each gate change, such as a freed worktree or an accepted output, and each disk rescan
tick as one rescan, and when one of the call's nodes settles it reconciles and tidies
the session's worktrees and says in chat that an output awaits approval, each from a
tracked task beside the call; an announcement reads a node another one is still settling
as running. A disk wait is announced once per wait, which ends only between calls, and a
failed call that was asked for a rescan is followed by another. A worktree removal takes
the worktree's Env gates through `GraphResources::write_environment` only when it may
inspect or delete the worktree: a stopped owner's worktree that unstarted nodes still
need stays without them, and releasing them wakes the executors that found the Env
taken. The permission and parked-status check still gates only the next call.

A run turns terminal before settlement stores its response. Hosts therefore report a
node as running while its live executor still settles it, sampling
`GraphExecutor::unsettled_executions` before reading progress. A finished run without a
response that no live executor owns, such as after a restart or a failed store, is
failed and needs an explicit retry.

A fresh node may coordinate several child utility calls through
`RunWorker::coordinate_recorded`. The node holds no utility slot, so its children never
queue behind it, and it settles only after every child finishes cleanup, keeping its Env
lease until then.

Explicitly launched graphs admit fresh nodes only as shared readers, routing writers
through task conversations. Each task node starts an isolated conversation, which also
reads the [session document](#session-document); its responses, provider continuation,
and usage persist before effects, and failed effects cannot publish a validated output
or session notes. Ordinary chat history and pending questions remain separate.

Writing task nodes in the session worktree run on the session's serial worker, so their
effects stay ordered with chat turns, sync, and publication; nodes in a
[standalone worktree](#standalone-worktrees) touch none of that and run beside it.
Read-only task nodes run beside it too, so independent readers overlap each other
instead of queuing. Their shared Env lease still excludes writers and ordinary session
work, which holds the Env exclusively. A reader leaves session status to its node's
graph lease, so it neither waits for nor hides a pending chat question. Stopping the
session cancels running readers too.

`SessionService::start_execution_graph` saves and starts a static graph in a prepared
session. Named provider-call limits are fixed at first launch and every charge and
refund is written to a durable ledger, so no relaunch refills spent calls. Only
`extend_execution_graph_budget` adds calls: it records one idempotent extension per
action ID, refuses canceled or completed graphs, and credits a retained driver's live
budget after the record commits. Launch limits stay unchanged, so a proposal graph still
relaunches against its approved limits. Acceptance uses `accept_execution_graph_result`
with an exact validated reference. Graph writers in the session worktree exclude
ordinary session work, merges, and focused-review readers.

## Resource Limits

Every `ExclusiveWrite` node also takes a slot of a writer pool that
`GraphResources::with_writers` sizes and every executor sharing those resources counts,
whatever its graph, session, or Env; readers take none. The executor asks for the slot
through `GraphDispatchRepository::claim_gated`, whose storage adapter asks a
`GraphAdmissionGate` inside the claim transaction once every dependency, Env, and
existing-execution check has passed, so a settled, blocked, or budget-exhausted node
never takes one. A writer the pool refuses stays unclaimed, as a node with a spent
budget does, and its executor lists it in `GraphExecutor::resource_waits` as
`GraphBlockedReason::WriterCapacity` with the slots in use.

Refused executors queue in arrival order: while any of them waits, only the first may
take a free slot, so a session running a chain of writers cannot starve another
session's waiting writer. Returning a slot, or growing the pool, wakes the first waiter
through `GraphExecutor::capacity_released`, and taking a slot wakes the next while slots
remain. An executor keeps its place only while it will scan again on that wakeup: after
a scan that reached every node and was refused a slot, whether it then awaits its
running nodes, which it does while also following the pool's wakeup, or returns `Ok` for
the host's next call. A scan that was not refused, a scan cut short by dispatch capacity
or the wave limit, a scan of a wave executor that admitted a node, and every early
return give the place up. Each scan ends by dropping the waits of the nodes it reached
without a refusal; a node a scan cut short never reached, also when a failed claim
stopped it, keeps the wait an earlier scan recorded. The host calls
`GraphExecutor::leave_writer_queue` when a driver parks, for example while its session
waits for an answer, and when it stops. Shrinking the pool stops no running writer; no
writer starts until fewer run than the new size. A slot is held from admission through
settlement, also when the driver that admitted the node is dropped.

Each admitted writer's run carries a build job cap of the host's cores divided by the
pool size, at least one, as `GraphRunRequest::build_jobs`. Agentty turns it into
`TurnRequest::tool_environment` with `ToolEnvironment::with_build_jobs`, resolved
against the user's environment, and every adapter hands it to the tool commands of its
backend; see [Build Job Caps](@/docs/agents/backends.md#build-job-caps).
`GraphUtilityRunner` runs fresh utilities, whose requests carry no tool environment, and
Agentty admits fresh nodes only as readers.

Agentty sizes the pool from the global `Graph Writers` setting, at most the graph
dispatch capacity of eight, at startup and whenever it changes. Its live driver report
projects each recorded wait into the progress of a pending node that waits for no
dependency. The terminal and remote devices show it as text.

A writer's claim asks one gate, once: the store hands it a `GraphClaimDemand`, whose
`new_env` carries a `GraphEnvDemand` with the largest measured worktree of the project
and the number of its worktrees being created or not yet measured when the claim would
reserve a task worktree. The executor's gate first asks
`GraphEnvResolver::admit_new_env`, whose default admits, and only then the writer pool,
so the order is count in the store, then disk on the host, then the writer slot, and a
node waiting for a worktree or for disk never joins the writer queue. Agentty's resolver
samples `FsClient::available_space` of the worktree volume in `locate`, when the
worktree does not exist yet, and answers with `DiskSpaceFloor::admit`: the
`Free Disk Floor` setting or twice the largest sibling, whichever is more, plus the
largest sibling, or, while none is measured, the floor or the default floor, whichever
is less, so only a floor below the default lowers it and a floor of zero reserves
nothing, for each worktree not measured yet, so nodes that become ready together are not
all admitted on one reading. A failed sample admits. A refusal deletes nothing: it
records `GraphBlockedReason::DiskSpace` with the bytes free and needed and the
unmeasured count as a resource wait, the driver says once in chat where to free space,
and it places the node again every minute while it lasts, with no Git command or size
walk. A node refused a worktree or disk space registers no wakeup: a node settling, a
worktree being freed, which wakes every driver, or that minute's rescan places it again,
and nothing else does; the driver forwards the other two to a call that still runs other
nodes. A refusal that counted unmeasured worktrees asks the sizer to measure the
project's ready ones (`list_unmeasured_task_worktree_sessions`), as startup does for
every project, so the rescan reads their sizes; a folder that is gone measures as empty.
`WorktreeLimit` and `DiskSpace` make the graph `Blocked` and release the session's
automatic review hold, as an exhausted budget does.

## Standalone Worktrees

A top-level `ExclusiveWrite` node may work in a task worktree of its session, its
[`EnvId::TaskWorktree`](@/docs/core-components/durable-components/env.md), instead of
the session worktree; its children share it. A proposal asks for one with
`"environment": "standalone"`, and resolution binds the worktree
`TaskWorktreeId::for_node` derives from the graph and node identities, so resolving the
proposal again at approval binds the same one. Validation requires one top-level node
per worktree, a writer with `SessionWorkflow` post-processing, since only its commit
puts its work on the worktree's branch, and IDs safe for Git and the filesystem.

`ExecutionGraph::task_worktree_base` decides the branch a worktree starts from, from its
top-level node's direct dependencies: a node in another task worktree brings that
worktree's branch, so the worktrees stack; a writer in the session worktree brings the
session branch; readers there bring nothing. A branch another such branch already starts
from adds nothing, and with none left the worktree starts from the session's base
branch. Two branches left is `GraphContractError::MultipleBases`, which asks to make one
of the nodes depend on the other. A child may depend only on work its worktree's branch
contains, and a top-level node never on its own children. Every writer such a dependency
names outside the dependent's own worktree must use `SessionWorkflow` post-processing,
or its edits would stay uncommitted where the worktree never sees them
(`GraphContractError::UncommittedDependency`).

A worktree's recorded `base_commit` is the tip of its base branch when it was created.
That branch holds one evolving commit, which a continued owner or a child amends, so the
base branch's tip can later differ from a dependent's recorded `base_commit`.

The store reserves the worktree inside its top-level node's claim, after every other
check and before the writer slot, as a `creating` record with that node as owner and the
base branch. At the session's limit the node stays unclaimed and its progress reports
`GraphBlockedReason::WorktreeLimit`, which makes the graph `Blocked`; children wait
until the worktree is `ready` (`GraphBlockedReason::AwaitingParentWorktree`), and a
retry of the owner reuses its record. A record that another node owns, or another
worktree whose names it shares, leaves the node unclaimed with
`GraphBlockedReason::WorktreeConflict`, whose message names both. Agentty's resolver
locates the worktree beside the session worktree and creates it in `prepare`: under the
worktree cleanup lane and a session status lease it refuses a branch of the worktree's
name that does not point at the recorded base commit, touching neither it nor its
checkout, discards what an interrupted creation left, fixes the base commit, adds the
worktree, prepares the backend, checks its isolation, marks it ready, and tells the
session chat. Nodes in a task worktree run beside the session worker, never change the
session's status or diff, and commit there as one evolving commit against the base
commit, with commit hooks in their own runtime's sandbox; their branch is never pushed.
That commit's message goes through `clean_forge_commit_message` before Agentty's trailer
is added, since the branch is later published as the node's pull request; one that
cleans to nothing reads `Update node` and the worktree's id.

`SessionManager::remove_task_worktree` removes one worktree for a
`TaskWorktreeRemovalReason`. It waits briefly for both Env gates, outside the cleanup
lane so a busy worktree never delays another's creation, then, under the lane, reads
what the worktree holds before it changes anything, once the record is still in the
state its reason was decided on (otherwise the answer is `Changed`): Git's lock on its
record, whether another worktree, such as one moved with `git worktree move`, is checked
out on its branch, whether its branch holds commits since the base commit or its
checkout is on another commit, and whether its folder holds uncommitted changes. Work
its reason may not discard keeps the worktree as it is, except for interrupted creations
and ownerless records, whose record goes while the work stays on disk. Only then does
`retire_task_worktree` move the record to `removing`, in the writer transaction claims
and expansions take, refusing while a queued or running execution works in it, so a
claim either precedes the retirement or finds the worktree being removed. For a stopped
owner's worktree it also refuses, from the session's current graph revisions, when the
owner moved past the execution the removal was decided on, or when a node still to run,
pending, retried, or waiting for answers, an expansion's included, works in the worktree
or starts from its branch while its own worktree is not ready yet
(`ExecutionGraph::worktree_dependents`). Removal refuses an identifier Agentty never
generates, resolves the repository from the session's worktree or project, deletes a
real folder without following links in it, unlinks a link or file in its place, lifts
the lock on the record of a worktree it left being created, which only its interrupted
`git worktree add` places, then prunes and deletes the branch only while it still points
at the commit it read and no worktree is checked out on it, so a commit or checkout made
meanwhile keeps the record. Any other lock keeps everything, and a removal that deleted
the record also deletes the harness directories of the attempts of the nodes that worked
there.

`SessionManager::reconcile_task_worktrees` picks each worktree's reason. A `removing`
record whose removal was cut off goes only when it holds nothing; otherwise it is put
back into use and the chat says so, since nothing records what allowed the removal. It
discards `creating` records no execution uses; removes the worktree of an owner canceled
through the inspector's confirmed node or graph cancel, which `TaskWorktreeLedger`
records for that execution and forgets after its first removal attempt, a busy one
included, with its uncommitted changes; removes the worktrees of other stopped owners,
failed, succeeded, or canceled by a stopped turn or a quit, only when they hold nothing;
and on merge or archive removes every worktree that holds nothing. A graph's driver
reconciles its session after each pass that settled or failed nodes and when it stops,
and the startup sweep reconciles every session that keeps a worktree. The chat hears
once of work left on disk, a worktree put back, or a removal that fails. The inspector's
`d` discards a parked owner's worktree in a tracked background task, asking for typed
confirmation when it holds commits or uncommitted changes, under the same check; once
the session merged or was canceled, nothing in it runs again, so it discards any owner's
worktree no execution works in. It also takes a record whose removal keeps failing. A
session cancel the terminal confirmed, and that proceeds, deletes every task worktree,
lifting the lock of one being created, so its record goes in the same pass, as its
prompt says; any other cancel reconciles them as ended, keeping those that hold work and
saying how many in chat.

`TaskWorktreeSpace` runs the space work of every session in the background, one run at a
time with at most one more of each kind pending. After a pass that admitted nodes, the
driver removes the harness directories (`task-<attempt>` under the harness base) of the
attempts a later settled attempt of the same node superseded, since a rerun replays its
history from the store, and asks for the session's worktrees to be measured:
`FsClient::directory_size` walks each ready worktree and its nodes' latest attempt
directories on a blocking thread, never following a link, and stops after 250,000
entries per directory, when `record_task_worktree_size` stores the size as a lower
bound. `SessionManager::task_worktree_usage` reads the sizes, which the inspector shows
in its header and beside each node's worktree.

Freeing space always asks. `SessionManager::reclaim_offer` lists, for each parked
worktree of the session (ready, no queued or running execution in it, a real directory
that passes the isolation check, and a clean status), the directories
`GitClient::tracked_rule_ignored_directories` returns:
`git ls-files --others --ignored --exclude-standard --directory` names the ignored paths
and `git check-ignore -v` the rule that decided each, and only directories decided by a
`.gitignore` file the repository tracks count, so nothing that only `core.excludesFile`,
`$GIT_COMMON_DIR/info/exclude`, or an untracked `.gitignore` ignores is offered. Each
directory of at least 1 MiB is listed with its size, unless its walk was cut short or
found a bare repository inside (a `HEAD` file beside `objects` and `refs`), which
`git clean` would remove. `f` gathers the offer in the background and the inspector
shows it with `ReclaimOffer::fit`, which keeps only what the listing pane shows, at most
ten rows; the rest is left out of the offer and counted. The renderer records whether
the whole listing fit, and only then does the typed word confirm. Once the user types
`reclaim`, `SessionManager::spawn_reclaim` goes through the listed worktrees of that
session only, stopping once the volume has the room the waiting node needs: under the
worktree's Env gates alone, it checks again that the worktree is parked, lists again,
and passes the intersection to `GitClient::clean_ignored`, which runs
`git --literal-pathspecs clean -f -d -X` in batches under the long command bound, where
a single `-f` leaves nested repositories alone. Only paths Git reports removing count;
the chat hears each worktree's outcome, and a reclaim that removed anything measures the
session again and wakes the graph drivers once.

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

The approval of a session's first graph proposal inserts its `session_orchestration` row
in the same transaction, with a provider-call pool of 200; later approvals, and canceled
proposals, change nothing, and sessions without a row keep plain chat turns. Whether a
session orchestrates is decided from that row alone, never from a brief having been
built, so a failed read cannot turn an orchestrated session's turn back into a writing
one once those turns are read-only. The row's `is_enabled` is the switch the graph
view's `O` turns, together with `is_automatic_turn_enabled`, in one transaction: while
it is off, no turn reads a brief, no automatic turn is claimed, no settlement is
recorded as an event, and switching it off refuses every directive still pending or
awaiting confirmation with `the orchestrator was switched off`. A turn that persists
while it is off records each directive it sent pending as refused with the same reason,
in the transaction that persists the turn, and applying a batch whose row reads off
applies nothing and says so in the chat. Each turn that answers a chat message the user
wrote carries an `OrchestratorBrief` that the worker builds through `AppServices` when
the turn starts; only message admission marks such a turn: a new or queued message,
answers to questions, or a shown message from a device. Prompts the host composes, such
as `/apply`, automatic fixes, hidden durable messages, task messages, review-thread
turns, and graph nodes, carry none. The brief reads only this session's state,
projecting each graph's progress once so its parts agree, and says it is partial when a
graph changed in between: the graphs a new graph request may extend, with their handles,
names, revisions, statuses, and calls left; each node's agent, status, parent,
environment, error, and the waits the inspector shows; the items waiting for a reply;
the session document's newest entries; the agent catalog; and the pool, worktree, and
writer use. Its `limits.calls_allotted_by_chat` counts the calls the chat allotted to
graphs it started or extended, not calls graphs spend from budgets the user approved, as
the inspector's `Calls n/200` does. Each identifier, note author, error, wait, and agent
description has its own bound, a node error loses home-directory paths and
credential-like words, and a worktree conflict is worded without internal graph
identities. The brief is bounded to 8 graphs of 16 nodes, 8 waiting items, 3 KiB of
notes, and 12 KiB in all, dropping notes, then agent descriptions, then the nodes of
settled graphs, then the oldest graphs; limits and waiting items stay. The turn's
`OrchestratorScope` keeps exactly the handles and identifiers the bounded brief lists.
The host applies every directive kind. It reads at most 8 of a turn's directives, at
most 2 of them `start_graph` or `expand_graph` and one expansion per graph; the worker
resolves each against the scope into the exact execution, output version, or revision
the brief showed and records it in `session_orchestration_directive`, `pending` or
`refused`, in the transaction that persists the turn, writing one `[Graph Refused]`
notice of one line per kind and reason with its count, plus one counting the entries
past that bound. An `AppEvent::OrchestratorDirectivesRecorded` then makes the reducer
apply each pending directive through the command gateway as
`CommandInitiator::Orchestrator`, under an action identity derived from its batch and
position, after checking its target is still the one the turn saw; it writes a `[Graph]`
or `[Graph Refused]` notice and records the outcome, which the next brief reports. The
gateway admits only withdrawing, answering, accepting, and resuming from that initiator;
that allowlist covers gateway mutations, and the store transactions of a pool extension
and of a structural directive, which each change several things at once, are the choke
point for the rest. A structural directive is a proposal the host writes and approves in
one step: `ag_session::directive_proposal` converts its nodes, each a task conversation
answering with a session turn whose `task` is its objective and whose shared request is
the user's message while nothing was steered in after it, and a neutral host sentence
otherwise, checking identifiers, agents, tasks, labels, and that dependencies and
parents name the directive's own nodes or ones the brief listed for the expanded graph;
`DirectivePublication` resolves it with the same choice and launch as a generated
proposal, so `ExecutionGraph::validate` checks it. After node directives, the reducer
refuses it when the session's graphs would hold more than 32 nodes still to run, a new
graph would get less than a call per node from the pool, up to the 48 a proposal's
budget gets, or the session is in a state a `/graph` approval refuses;
`GraphProposalRepository::publish` then runs the checks of `create`, the body of
`approve`, the allotment, and the directive's settlement in one write transaction,
keeping an expansion's shown revision, allotting exactly the new graph's budget, and
refusing while the user's own proposal is generating or awaits approval, and the graph
launches as an approved proposal does. Its proposal identity starts with
`orchestrator:`, and `GraphProposalRepository::latest` leaves such proposals out, so
every surface of the pending proposal reads the user's. Until node pull requests land,
`ORCHESTRATOR_WRITERS_SHARE_SESSION_WORKTREE` keeps every writer in the session
worktree. The reducer applies only the batch the event names, so a pending directive of
an earlier turn never runs after a later message. A model-written answer reaches the
node as `GraphNodeContinuation::OrchestratorReply`, framed as the orchestrator's and
never as the user's reply; its notice quotes a bounded line and says when it shortened
it, and the node's conversation keeps the whole answer. Accepting an output needs the
user's own turn, and forwarding needs the user's message verbatim: a turn answering
questions, or one a later prompt was steered into, has nothing to forward. An extension
does not go through the gateway's budget mutation: it refuses a completed graph as that
mutation does, then allots its calls from the session's pool and records the budget
extension in one store transaction, and a grant tells paired devices to refetch; the
user raises the pool with the terminal-only `ExtendSessionCallPool` mutation. A cancel
is never applied from a directive: it waits as `awaiting_confirmation`, the session view
asks, and only the user's confirmation admits it for that exact execution; the brief
lists it as a waiting confirmation until then. A second cancel of an execution already
asked about is refused, and a cancel whose execution ended before the answer is closed
as moot instead of asked. An outcome counts as reported only while it still holds the
state the brief showed. Directives a restart left pending or unanswered are refused at
startup, and a failed refusal fails startup, as switching the orchestrator off refuses
its session's. While its orchestrator is on, a terminal message of an orchestrated
session reaches the orchestrator unless `n` moved it to a waiting item, and while it is
off it answers the first waiting item, as in a session without one; the session API
keeps answering items first, and no orchestrator mutation is served to remote devices. A
brief that cannot be read lets the turn run without one.

In an orchestrated session, the host reconciles `session_orchestration_event` with the
stored state of each graph a proposal launched: when its driver starts, after every pass
whether the pass succeeded or failed, as nodes settle beside a running pass, and after a
withdrawal, which may complete a graph no live driver runs. It records one event per
node whose latest execution succeeded, failed, or asked, and one when the graph
completes at a revision, unique by session, kind, graph, node, and execution or
revision, so a repeat records nothing; a canceled or withdrawn node records none. An
execution whose settlement its graph's executor has not stored yet, sampled just before
the read, waits for a later reconcile rather than reading as failed. Only executions
created since the session first orchestrated, its `enabled_at`, count, so nothing that
ran before is announced; a graph whose every execution is older records no completion.
The switch never moves `enabled_at`; switching on sets `switched_on_at`, and a
settlement counts only while the switch is on and when its execution's run finished at
or after `switched_on_at`, or has not finished, so what settled while the orchestrator
was off is never recorded and work still running when it is switched on is. A reconcile
reads the node results and graph name only for settlements not recorded yet, and writes
nothing when none is new. Each event carries its `[Graph]` notice, naming the node and
graph in code spans with a failure's cleaned error on one line; one transaction marks
the event announced, only if it was not, and appends the notice to the transcript, so
each notice is written exactly once, even by reconciles in two processes, and a notice
that fails to be written stays for the next reconcile. Once the last reconcile in flight
for a session ends after one recorded events, the session is reported updated once for
that wave. A question and an output awaiting approval have their own notice instead. The
excerpt, the node's answer, error, or questions, keeps its lines, is stripped of hidden
characters and redacted like node errors, and is cut to 1024 bytes as escaped. The next
user chat turn's brief lists up to 16 unclaimed events, oldest first, each excerpt an
equal share of 4 KiB, halved for the brief's size but never below a short start; the
turn claims exactly the events it lists when it persists, in `claimed_batch_id`, and a
turn that fails first leaves them for the next one. A row of a kind this version does
not know is skipped and stays unclaimed. A user turn also shows and claims the events of
an automatic turn that ended before it finished.

The app starts an automatic orchestrator turn in a session that has an unclaimed event
younger than an hour once the whole session is quiescent; older events wait for the
user's next brief. When the app starts it looks once at every session of every loaded
page, so events no turn claimed before a quit start a turn if they are that young. It
looks whenever the app reports the session updated, which includes when a turn of the
session ends, when the user cancels a proposal or a graph or withdraws a node, and when
the session's last settlement reconcile in flight ends having recorded events or after a
look found it reconciling. A look whose read fails looks again 10 seconds later.
Quiescent means all of these hold:

- the session is in review or watching;
- its worker neither runs nor holds work, no message is queued, and no chat turn's
  operation is queued or running, so a message the user just sent keeps the session busy
  before its turn shows in the status;
- no reconcile is in flight;
- no proposal of the user's generates or waits for approval;
- no cancel waits for a confirmation;
- no node is queued, running, or settling, asks a question, or has an output waiting for
  acceptance;
- no pending node waits only for a resource the host frees itself (the workspace, worker
  or writer capacity, a parent's worktree, a worktree conflict, or disk space), or for a
  resume.

A failed node or graph counts as quiescent, and so does a pending node with a reason the
brief reports and only a directive or the user lifts, whatever else it waits for: a
spent budget, the worktree limit, an unmet dependency, or a withdrawal. One store
transaction then queues the turn under a new batch, counts it, allots its 3 calls from
the pool, and claims the 16 newest unclaimed events for it, as many as a brief lists,
through `claimed_batch_id`, oldest first, so the event that started it is among them;
older ones stay for the next turn or the user's brief. The turn is recorded in
`session_orchestration_automatic_turn`. The turn's brief lists exactly those events and
offers only `start_graph`, `expand_graph`, `resume_graph`, and `extend_budget`, and the
brief's rules say the host started it and that it can only direct graphs. Its prompt is
host text that names nothing a model or node wrote. It runs read-only and offline, as
[the backends page](@/docs/agents/backends.md) states for each backend, with its branch
effects withheld and a budget of 3 provider attempts, and a message the user sends
meanwhile waits behind it instead of being steered into it. The nodes of the graphs it
starts or extends run with their own permissions, network included.

The turn's directives carry its batch, and when it finishes it gives back the held
events its record does not list. A turn that applied none, because it sent none or the
host refused them all, no longer counts; its calls stay allotted, since the pool never
takes calls back. A turn that fails, is stopped, or is skipped, and one a restart left
queued, is released: a notice says so, its events never start another automatic turn,
and the next user turn's brief shows them. A failed turn stays counted, so failing turns
stop at the cap; a stopped, skipped, or restarted one gives its count back. A turn is
never queued for a session in `Question`, and one that finds its session there, or
cannot build its brief, is released before it runs. A `[Automatic Turn]` notice names
each turn's place in the row and the settlements that started it. Three counted turns in
a row, or a pool with fewer than 3 calls left, stop automatic turns with one notice
until a message the user writes to the chat, queued or not, or their answers to its
questions, start a new row; a reply to a node's waiting item does not. Raising the pool
in the graph view looks at the session again, so the turn the notice promises starts.

Unattended provider calls stay bounded: at most 3 provider attempts per automatic turn,
at most 3 counted automatic turns per message the user writes, and every claim takes 3
calls from the session's pool, which only the user raises.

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
