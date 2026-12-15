+++
title = "Graph Proposals"
description = "Generate, approve, and follow a graph of nodes in a session: proposals, standalone worktrees and pull requests, replies, the orchestrator, the inspector, and session notes."
weight = 7
+++

In a prepared idle session, select `/graph`, describe the task, and press `Enter`; `Esc`
disarms it and keeps your draft. The composer title shows `Graph`, and pasted images
reach generation and every proposed node. Generation reads the workspace; no node runs
until you approve. A session can hold [several graphs](#several-graphs-in-a-session):
generation either starts a new graph or adds work to one the session already has. Nodes
run the agents of [Agent Definitions](@/docs/usage/agent-definitions.md).

<!-- more -->

## Proposal Pane

Chat and questions stay in the left pane. The right pane, at most 35% of the width,
shows the proposal version and how many nodes are done in its title. Below the overall
status, a progress bar fills green for finished nodes and blue for working ones. Nodes
form a timeline: each node's status glyph leads its name, with the status (Waiting,
Working, Needs your input, Done, Failed, Uncommitted, or Canceled) on the right and its
model and the reasoning effort it runs at, such as `claude-opus-5-5 [high]` (the
session's current effort for task conversations, `high` for fresh nodes), then its
objective wrapped underneath, up to 128 characters. The rail between nodes names what
each one waits for, such as `after inspect` or `needs report accepted`; it is dotted
(`┊`) while blocked and solid (`│`) once satisfied. When space runs out, objectives
shrink to one row and are then hidden along with models; when the graph is still taller
than the pane, a one-row-per-node summary prioritizes nodes needing attention, each
parent with its children, and counts hidden nodes. Proposals are restored when you
reopen the session or restart Agentty.

A node can have children: steps of the same deliverable that share its workspace, such
as tests for the change it makes. Children appear indented under their parent, in the
order they were proposed, and a line such as `1 of 2 children working` or
`2 of 2 children done`, with `· 1 failed` in red when a child failed, shows how they are
doing. Children cannot have children of their own, and they run like any other node: a
node waits only for the nodes it depends on, so a child waits for its parent only when
it depends on it, and nothing waits for a parent's children unless it depends on them.
The inspector preview numbers children under their parent, such as `1.2`.

While a proposal is generated or a reply is being decided, a **Draft** or **Review**
session shows **InProgress**, starting as soon as you send the message. A running graph
keeps the session **InProgress** while any of its nodes runs, including between a node
and the next node it unblocks; it returns to **Review** once the graph finishes or waits
for you. A message sent meanwhile starts at once. `Ctrl+C` cancels generation or drops
an undecided reply.

Independent read-only nodes run at the same time. Nodes that change files run one at a
time, and never while a read-only node or a chat turn uses the workspace. Across all
sessions, at most the
[`Graph Writers` setting](@/docs/usage/workflow.md#usage-settings-scope) of them run at
once; one that waits for a slot shows a reason such as
`Waiting for build capacity (2 of 2 writers running)` in the inspector. See
[Graph Resources](@/docs/core-components/execution-components/graph-resources.md) for
the slots and the [capped build jobs](@/docs/agents/backends.md#build-job-caps) they
carry.

## Standalone Worktrees and Pull Requests

When your request asks for separate branches or separate pull requests, the proposal can
make a node standalone: it and its children then work in a worktree of their own beside
the session's, so standalone nodes run at the same time as each other and as your chat.
Each is created when its node starts, which the chat reports, such as
`[Worktree] Created wt/1a2b3c4d-5e6f7a8b for node api from main (2 of 10 worktrees in use)`;
it starts from the branch of the work its node depends on, or from your base branch. The
node commits there, on its own branch, which does not reach the session's branch and is
pushed only once you [allow publishing](#usage-node-publishing); the chat names the node
and branch of each such commit. A session keeps at most 10 worktrees; the inspector
header shows the use and the space they take, such as `Worktrees 2/10, 3.4 GiB`, and a
node that would need another shows `Waiting for a worktree (10 of 10 in use)`.

A commit made in such a worktree is written to notify nobody and close nothing once the
branch is published: Agentty puts a space after the sign of each mention and issue
reference, such as `@ alice`, `# 12`, `! 12`, and `GL- 12`, drops leading draft markers
such as `Draft:` and `[WIP]` from the subject, reads `fixup !` for a `fixup!` or
`squash!` there, shows a CI skip marker such as `[skip ci]` as `[ skip ci]`, and escapes
a body line that starts with `/`, so a forge runs no quick action from it.

<a id="usage-node-publishing"></a> Agentty publishes a node's branch only after you
allowed it for the session. When a session whose graph has nodes with worktrees of their
own is in view, or its graph is, and you are not typing, Agentty asks once per session
each time it starts:

```text
Publish this session's node branches to `origin` at https://github.com/acme/repo?
Agentty will push each finished node's branch there, as commits by Ada <ada@example.com>,
and open a draft pull request for it with `gh`.
```

On GitLab the second paragraph says merge request and `glab`. The question names the
remote, the address of the repository it resolves to, and the commit identity from your
Git configuration, each with control and invisible characters written out. `y` allows
publishing, `n` or `Enter` keeps it off, and `Esc` closes the question without deciding;
it starts on `n`, and until a frame showed all of it, only `Esc` works. Your answer
covers that remote and repository under that identity: when the remote moves to another
repository, the nodes wait for your answer again. An answer starts a publishing check
and says so in the chat, such as `Publishing is off for this session's node branches.`
after `n`. Press `P` in the graph view to be asked again while the nodes wait, or after
`n`. Without a commit name and email in your Git configuration, the question cannot open
and the chat says so. Not covered: remotes other than `origin`, forges other than GitHub
and GitLab, sessions whose remote Agentty did not record or you did not confirm,
`agentty run`, and paired devices, which never ask. On GitLab, each node's branch gets a
draft merge request that keeps its source branch when it merges, so the merge requests
built on it keep their base; see
[Forge Authentication](@/docs/usage/forge-authentication.md#usage-forge-authentication-gitlab-nodes)
for the token and versions it needs.

Once Agentty has recorded a pull request for a node's branch, the inspector shows it in
a row under the node, in the forge's words: `PR #12 draft` or `MR !12`, then `merged` or
`closed` when it ended, what Agentty last read about an open one, and, after `problem:`,
the reason publishing is stuck, or, after `worktree kept:` on a merged one, why its
worktree was not removed. While the node waits for your answer to the question above,
its row says `waits for your OK to publish (P)`; once you answered no,
`publishing is off (P)`. The row is not a node, so `j` and `k` skip it. The node's
details give the address and the branch it merges into, and `v` opens the address in
your browser, but only when it is the one your repository's `origin` remote gives that
number on that forge; otherwise a notice says it was not opened. `v` reads the remote
from the session's folder, so once the session has merged or been canceled and that
folder is gone, the row stays but `v` says it cannot read the remote.

Agentty follows each open pull request and reports what it does in chat, one
`[Pull Request]` line per action, in the forge's words:

- <a id="usage-node-pull-request-fixers"></a>**Failed checks:** Agentty adds a fixer
  node under the node, such as `fix-1a2b3c4d-1-1`, which works in the same worktree and
  pushes its changes to the same pull request. While the graph is paused, one line asks
  you to resume it.
- <a id="usage-node-pull-request-ready"></a>**Ready for review:** once its checks pass,
  Agentty marks the draft ready, such as
  `Draft #12 for node "api" passed its checks and is ready for review. Merge it on GitHub.`
  A draft it leaves a draft gets one line saying why, and you can mark it ready
  yourself. Agentty never merges.
- <a id="usage-node-pull-request-stacks"></a>**Stacks:** a pull request of a node built
  on another node's work targets that node's branch, and on GitHub Agentty links the
  line they form into a stack with `gh stack link`; the row then says `stack 7`, or
  `in a stack`. Without the
  [`gh-stack` extension](@/docs/usage/forge-authentication.md#usage-forge-authentication-gh-stack),
  the row says `base set by hand` and the chat gives the command that links them. Checks
  may not run on a pull request whose base is not your base branch.
- <a id="usage-node-pull-request-merged-base"></a>**Merged base:** when the pull request
  below a node's merges, Agentty rebases the node's branch onto the branch it merged
  into and pushes it to the same pull request, such as
  `Rebased node "ui" onto main after draft #12 merged`; a fixer node resolves a
  conflict.

[Checks Follow-up](@/docs/core-components/durable-components/node-pull-request.md#checks-follow-up),
[Pull Request Stacks](@/docs/core-components/durable-components/node-pull-request.md#pull-request-stacks),
and
[Restacking](@/docs/core-components/durable-components/node-pull-request.md#restacking)
own the rules: how often Agentty looks, how many fixers run, when a draft counts as
passing, and when an action waits or is not taken.

Discarding a node's worktree, canceling a node, a graph, or the session, and a cancel
the chat asks for never close a pull request or merge request, change its record, or
delete or push a branch on the remote; they remove only what is on your machine. Each
confirmation names the open ones of the work it removes, as
`The draft pull request #12 stays open and its remote branch is not deleted.` or, on
GitLab, with `merge request !4`. Close it on the forge yourself when you do not want it.

## Worktree Space

A new worktree is created only while the disk has enough free space, as
[Disk Floor](@/docs/core-components/execution-components/graph-resources.md#disk-floor)
sets from `Free Disk Floor`; otherwise its node shows
`Waiting for disk space (5.0 GiB free, 60 GiB needed)` and starts once there is room.
Agentty deletes nothing on its own to make room. The inspector shows the size beside a
node's worktree; a size starting `at least` comes from a walk stopped early in a very
large directory.

Press `f` in the graph inspector to see what you can free: after a short measuring step
it lists, for each of the session's worktrees whose nodes are not running and that hold
no uncommitted or untracked files, the ignored directories of at least 1 MiB that your
repository's committed `.gitignore` files name, such as `target/`, with their sizes and
the total. Everything it would delete is on screen; when more than fits, the rest is
left out, and the list says how many, for another round. Type `reclaim` to delete them
for good; Agentty deletes only listed directories still ignored that way, stops once a
waiting node has room, and says in chat what each worktree freed. Files, directories
that only your personal or per-clone ignore rules ignore, and directories with a Git
repository inside are never listed.

Agentty never drops a worktree's uncommitted changes or commits unless a confirmation
said so. A worktree gives its place back when:

- you cancel its running standalone node with `c`, or its graph with `x`; both
  confirmations say that the worktree goes with the changes it has not committed, and a
  worktree whose branch holds commits stays. Stopping a turn or quitting Agentty stops
  the node without dropping anything;
- its creation fails, or its node fails or succeeds and the worktree holds nothing;
- you press `d` on its stopped standalone node in the inspector, or on any node that
  owns one once the session has merged or been canceled, which deletes the worktree and
  its branch in the background and reports in chat how it went; when the worktree holds
  commits or uncommitted changes you type `discard` first. While a node of a running
  graph that works in it, or that starts from its branch, is pending or waits for
  answers, the worktree stays; withdrawing those nodes or canceling their graph frees
  it;
- the session merges, for each worktree that holds nothing;
- its pull request merged with what Agentty pushed; the chat says
  `Removed the worktree of node "api": draft #12 was merged`, and otherwise the pull
  request's row says why after `worktree kept:`. See
  [Freeing a Merged Worktree](@/docs/core-components/durable-components/node-pull-request.md#freeing-a-merged-worktree);
- Agentty restarts after a crash cut its creation short.

So a session sits at 10 of 10 only while its worktrees hold work you have not discarded.
A removal that keeps failing, for example because Git keeps the worktree's record
locked, is reported in chat once; fix the cause, then press `d` on its node to try
again, or delete the session.

Canceling the session in the terminal removes its worktrees and their branches, and with
them any work on them that was not published; its confirmation says how many it keeps. A
cancel from anywhere else, such as a paired device or a closed pull request, removes
only the worktrees that hold nothing and says in chat how many it kept; press `d` on
their owners' nodes in the session's graph view (`w`) to discard them.

## Replying to Proposals and Outputs

Reply in chat to act on a pending proposal. The session model decides what your reply
means:

- Clear approval, such as "run it", approves the displayed version and starts it.
- A clear request to discard, such as "cancel", cancels the proposal.
- Anything else, including answers and requested changes, generates a new version within
  the generation limit.

When unsure, it revises. Wait for each decision before replying again. Images in a
revision reply carry over to every later version; a reply with images always revises, so
send a text approval afterward. At the generation limit, it approves without the images
and says so.

Questions from a pending proposal or running node open in the same panel as
[clarification questions](@/docs/usage/workflow.md#usage-clarification-loop), and
answers go to the exact version or node that asked. `Ctrl+C` closes the panel; reopen
the session to show it again, or reply in chat. A paused graph continues once you resume
it from `w`.

Approval does not accept later outputs. When a node waits for another node's output to
be accepted, the producer shows **Awaiting your approval**, and chat shows its output
with a prompt to approve it. A chat reply to it accepts it, as with "start
implementing", or sends revision guidance; replies with images always revise. Outputs
already consumed by a started dependent, or from nodes without a task conversation, can
only be accepted. A paused graph, such as one restored after a restart, still shows the
output as awaiting approval, and your reply resumes the graph before acting on it. This
applies to the session's newest graph only: an older paused graph's output needs a
resume from `w` first, and the panel says so instead of counting it as waiting for your
reply.

When several items wait for a reply, such as outputs of two graphs, a node's questions,
and a pending proposal, replies answer them one at a time in the order they arose. The
composer title names the item your next reply answers, such as
`Reply to research › inspect (1/2)` or `Reply to proposal`; press `n` in session view to
move to the next waiting item. In a session whose chat orchestrates its graphs, your
message reaches the chat's model instead until `n` moves it to an item; see
[Orchestrator](#orchestrator). A reply goes only to the item the composer named: if that
item stopped waiting, or a new item started waiting before the title showed it, the
reply is refused and keeps its draft so you can check the title and send it again.
Messages from a [remote device](@/docs/usage/remote-control.md) answer only what the
device shows, never what you chose with `n`; see
[reply order](@/docs/core-components/execution-components/graph-proposals.md#reply-order)
for the exact rule.

## Orchestrator

Once you approve a session's first graph proposal, the session's chat orchestrates its
graphs: each message you write reaches the session's model with a status of the
session's graphs, so it can say what runs and why a node waits, and act on them for you.
Prompts Agentty writes for you, such as `/apply` or an automatic fix, carry no status.
While items wait, the composer title reads `Chat (2 waiting)` and your message still
reaches the model; press `n` to move it to a waiting item for a direct reply, and again
to move back.

While the orchestrator is on, its chat only plans and delegates: each turn on your
messages reads the session worktree but never edits, commits, or pushes; the nodes it
starts do the writing. Prompts Agentty writes for you still edit as before. Press `O` in
the graph view for an ordinary chat that edits.

From your message, the model can withdraw a node that never started, answer a node's
waiting question, accept an output you asked it to accept, resume a paused graph, add
calls to a graph's budget from the session's pool, add nodes to one of the session's
graphs, or start a new one. A graph it starts runs without a proposal to approve, with
calls from the session's pool; `/graph` still shows you one. A writer it starts works in
a worktree of its own, and its branch becomes a draft pull request once you
[allowed publishing](#usage-node-publishing). That writer starts from the base branch,
or from the branch of the writer it depends on, so it does not see work the session's
worktree holds unpublished unless the model gives it the session's worktree. A reader
that is not a step of a writer reads in the session's worktree. Graphs that already
exist keep their worktrees, and a `/graph` proposal keeps its writers in the session's
worktree unless your request asks for separate pull requests. Each action shows a
`[Graph]` notice, and anything the host refuses shows `[Graph Refused]` with the reason.
A cancel of a running node never happens on the model's word: the terminal asks you to
confirm it. The inspector header shows the session's pool, such as `Calls 20/200`: the
calls the chat has allotted to graphs, not the calls graphs spend from budgets you
approved. Press `b` in the graph view, with no spent budget selected, to raise it.

When a node succeeds or fails, or a graph completes, the chat shows it once, such as
`[Graph] api of writers succeeded.`; a node's question or an output awaiting your
approval shows its own notice instead. Once nothing in the session runs or waits for
you, an automatic turn acts on what settled in the last hour on its own, shown as
`[Automatic Turn] 1 of 3, started by 2 settled events: …`. It never edits files,
commits, pushes, or uses the web; it can only direct graphs, and canceling, withdrawing,
answering, and accepting outputs stay with you. Stop one with the same key as any turn.
After three automatic turns in a row that changed something, the chat says once that the
orchestrator has settled work it has not acted on; send a message to continue.

Press `O` in the graph view to switch the orchestrator off, and again to switch it on;
while it is off the graph view's header shows `Orchestrator off`, your messages carry no
status, no automatic turn starts, graph actions still waiting are dropped, and running
graphs keep running. A message you type then answers the first node question or output
that waits, as in a session without an orchestrator, and reaches the chat's model only
when nothing waits. `/graph` works either way. See
[Orchestrator](@/docs/core-components/execution-components/orchestrator.md) for the
directives, limits, and exact rules.

## Several Graphs in a Session

A session can hold several graphs, such as one or more research rounds and then an
implementation built from what they found. `/graph` names no graph: generation sees the
graphs earlier `/graph` requests launched that can still take work, up to eight with
those that can still run first, each with its label, status, and nodes, and either
starts a new graph with a short label, for a separate deliverable or a new round of
work, or adds nodes to one of them, for more work toward that graph's deliverable.
Canceled graphs, focused reviews, and graphs that ran before provider-call spending was
recorded are never offered. When the choice is unclear or names a graph it was not
shown, generation asks which one you mean instead of guessing. `/graph` is hidden while
a node runs, so use it when the graphs are paused, wait for you, are between nodes, or
have finished. Graphs run at the same time when their nodes allow it: read-only nodes of
different graphs overlap, and nodes that change files still run one at a time.

When a proposal adds work to a graph, the preview lists only the new nodes and names the
graph; you approve, revise, or cancel it by replying in chat as usual. New nodes can
wait for that graph's nodes and use their outputs; nodes that already ran or wait for
you keep their state. A completed graph can take more work too: **Completed** means
every node the graph has now finished, and the added nodes run while the graph shows
running again. Approval runs the new nodes from the graph's remaining provider calls,
and resumes the graph if it is paused or completed. If the graph changed after you
asked, approval fails; ask again. Canceled graphs take no more work.

Beside the chat, a session with one graph shows it with its label in the panel title.
With several graphs, the panel lists each one by label, or `graph N` without one, with
its status and how many of its items wait for your reply; running and waiting graphs
show their nodes, completed and canceled ones stay one line, and a pending proposal
follows them. `N` is the graph's place among the graphs your `/graph` requests launched,
canceled ones included, so it never changes; two graphs with the same label show it
beside the label, as `research (graph 2)`. The inspector, the composer, and the
proposal's questions and preview use the same names.

Duplicate approvals do not launch again. Pending proposals and undecided replies, to a
proposal or to an output awaiting approval, survive a restart or project switch. A
recovered proposal reply loses its images; a recovered output reply keeps them and
resumes its graph. Stopping the session abandons an undecided reply. Approved graphs
keep the limits fixed at approval and resume after restart with their remaining provider
calls.

## Execution Graph Inspector

Press `w` in session view to inspect the latest proposal or saved execution graphs,
including branches and joins. It shows the proposal version, model, captured agent
instructions, objectives, access, dependencies, output gates, limits, execution state,
blocked reasons, questions, and output versions. The node list shows children indented
under their parent, with the parent's progress across them when the column fits it. It
opens on the first row, and `j` / `k` move through it in that order; a node's details
name its parent or its children. The header names the selected graph's position among
the session's graphs, its name, revision, status, how many of its items wait for your
reply, and how many outputs await approval after a resume; `[` and `]` move between
graphs. A header wider than the terminal breaks onto further rows between those parts,
so each part stays readable. Opening it never starts work. See
[Keybindings](@/docs/usage/keybindings.md#execution-graph-inspector) for navigation.

Available controls appear below the graph. `a` accepts the displayed output, `e` sends
revision guidance to that node's task conversation, `t` retries a failed node, `s`
resumes paused dispatch, and `x` cancels the whole graph permanently after you type
`cancel`. `d` withdraws a node that has not started, together with the nodes that depend
on it; a parent also takes its children. A child takes only its own dependents, which
include its parent, and through it the other children, when the parent depends on it.
Nothing that started can be withdrawn: if any of these nodes started, the inspector says
which one and through which nodes, and withdraws nothing. A withdrawal of one node that
leaves other work pending happens at once; one that takes more, or that leaves nothing
to run, first lists what it takes and asks you to press `Enter`. The notice lists the
children, then the other nodes it took.

Withdrawal is permanent. Once nothing is left to run, the graph completes: its driver
stops and a deferred automatic review can start. A later `/graph` request can still add
work to it, as to any completed graph, but no new node can depend on or join a withdrawn
one. To replace a step, approve its replacement first, then withdraw the old step.

`c` stops one running task node after you type `cancel`, while the rest of the graph,
including that node's children, keeps running; its dependents then wait until you retry
it. A fresh utility node stops only with its graph, which the controls say. A node
stopped after its turn applied changes leaves them in the session worktree, and a retry
runs on top of them. Answer node questions in session chat. Retry and answers record
intent; they do not resume a stopped graph, unlike a chat reply to an output awaiting
approval. A rejected reply keeps its draft: press `Ctrl+r` to refresh and resubmit, or
`Esc` to discard it.

A node whose turn finished but whose commit failed does not fail its graph. It waits as
`Uncommitted`, its work left in its worktree, and its details name the error. Fix the
cause, such as a failing hook, then press `t` to commit again: only the commit runs, and
the turn does not. A hook that cannot run because a tool is missing from the commit
environment is reported as such at once, without commit assistance; install the tool,
then retry. Press `e` to run the turn again with guidance instead. A retry that only
commits adds none of the turn's session notes.

Provider-call limits are fixed when a graph first launches, and resuming continues from
the calls that remain; a node whose budget is spent stays blocked. To continue it, press
`b` and type how many calls to add, from 1 to 1000. Each increase is recorded and never
happens on its own; completed and canceled graphs cannot get more. Nothing replays
automatically on restart; only a chat reply you sent before it is still applied.
Focused-review graphs can be inspected and canceled here; regenerate them with `f`.

## Session Notes

Graph nodes share notes through one document per session, kept across all its graphs:
each node that runs a task conversation reads it when it starts and can add up to five
short findings, decisions, or hand-offs for the nodes after it. A node's notes are added
once its commit or other follow-up step succeeds and it asked you no question, just
before the node finishes; a node stopped or failing in that last moment can leave its
notes in place, and a retried or continued node may add similar notes again. Press `N`
in session view or the graph inspector to read it; entries are listed oldest first with
their version and author, and the panel refreshes as nodes add notes. A note can be at
most 2 KiB and the whole document 32 KiB; notes that do not fit are not added, and one
`[Session Notes Warning]` in chat says why. You cannot edit notes, but `x` clears the
whole document after you type `clear`; if a note arrives while you type, the
confirmation closes so you can look again. Clearing hides every note from the nodes that
start afterwards, including hand-offs meant for nodes that have not started yet; the
panel keeps the history.

Programmatic integrations can track outcomes through the
[Task API](@/docs/core-components/durable-components/task.md) and query, answer, retry,
resume, extend, or cancel graphs, and withdraw or stop their nodes, through
`SessionService`; see
[Execution Graph](@/docs/core-components/durable-components/execution-graph.md).
