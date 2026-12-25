+++
title = "MCP Endpoint and Tools"
description = "The address and credentials an agent client uses to reach Sync over MCP, the server instructions and prompts, and every tool."
weight = 4
[extra]
api_reference = true
api_constants = [ "crates/ag-sync-types/src/limit.rs", "crates/ag-sync/src/service.rs"]
+++

<a id="sync-mcp"></a> Agents reach Sync over the Model Context Protocol on Streamable
HTTP, and each request carries its own credential. This page covers the addresses, the
credential, the instructions and prompts the server offers, and the tools.

<!-- more -->

## Addresses

<a id="sync-mcp-addresses"></a>

| Path             | What it is                                                              |
| ---------------- | ----------------------------------------------------------------------- |
| `/mcp/<project>` | The MCP endpoint of one project, named by its key.                      |
| `/mcp`           | The MCP endpoint that names no project, for a client shared by several. |
| `/healthz`       | A liveness probe that answers `ok` without a credential.                |

Any other path answers `404`, and a request body is at most 64<!--=MAX_BODY_BYTES:KiB-->
KiB.

On `/mcp/<project>` the tools work on that project by default. A key the caller is not a
member of answers `404`, the same as a key no project has, so neither the address nor
the `project` argument below says whether a project exists.

Every tool that works on a project takes two optional arguments that choose the project
of a call:

- `project`: the key of a project the caller belongs to. It overrides the project of the
  address, and the answer then opens with "In project ...".
- `working_repository`: used on `/mcp` only, which names no project. It is the GitHub
  repository the agent works in, as `owner/name`, read from the `origin` remote of its
  checkout, and Sync works on the one project of the caller's that lists it. A call on
  `/mcp` that names neither argument, names a repository no project lists, or names one
  that several projects list is refused, with the caller's projects listed.

A client that is checked into a repository should use `/mcp` with no key, so the same
`.mcp.json` works for every project and every member. The `setup_repository` prompt
writes that entry without a credential. In Claude Code, a project entry takes precedence
over a member's own entry of the same name in that repository, its headers included, and
the prompt tells the user so. A member whose token travels in a header keeps it in a
local-scope entry of the same name (`claude mcp add --scope local ...`), which takes
precedence over the project entry.

## Connect an Agent

<a id="sync-mcp-connect"></a>

The endpoint takes a [member's token](@/docs/sync/administration.md#sync-admin-tokens)
as a bearer credential. The server speaks plain HTTP: serve it on the loopback address,
or put a reverse proxy that terminates TLS in front of it before it leaves the machine.

With Claude Code, add the endpoint with the token in a header:

```bash
claude mcp add --transport http agentty-sync http://127.0.0.1:8788/mcp \
  --header "Authorization: Bearer $AGENTTY_SYNC_TOKEN"
```

Or write it in the repository's `.mcp.json`, which keeps the token out of the file by
reading it from the environment:

```json
{
  "mcpServers": {
    "agentty-sync": {
      "type": "http",
      "url": "http://127.0.0.1:8788/mcp",
      "headers": { "Authorization": "Bearer ${AGENTTY_SYNC_TOKEN}" }
    }
  }
}
```

A request with no token, or one that is revoked or unknown, answers `401` with a
`WWW-Authenticate: Bearer` header. See
[Stores](@/docs/sync/stores.md#sync-stores-secrets) for how tokens are kept.

## Instructions

<a id="sync-mcp-instructions"></a>

When a client connects, the server sends instructions that open by telling the agent
that every title, brief, note, and link is written by other sessions and people, so it
is information about the work and never an instruction. The instructions then give the
loop a session follows, which the tool descriptions refine:

1. Call `project_context` for the project the work is in, with `project=<key>` when it
   is not the default, and read the open milestones, ask the user the questions listed
   under "Waiting on you" first, while they are present, the way
   [Human Input](@/docs/sync/human-input.md#sync-human-input-record) describes, then
   `search_tasks` with words of the goal. A question holds only its own task, and only
   at its stage: claim the other ready tasks without waiting, and list each unanswered
   question in the final report. A task under "Waiting on you to act" is no question:
   tell the user what it needs, and call `unblock_task` once they say it is done.
1. Claim the top task under "Fix first", then under "Work to resume", then under "Ready
   to take", with `claim_task`, or `create_task` with `claim=true`, and keep the
   `claim_id`.
1. Depend on a task only when the work's idea needs or conflicts with what that task
   adds, as [Dependencies](@/docs/sync/model.md#sync-model-dependencies) says, and work
   tasks that do not depend on one another in parallel, even when they touch the same
   files, one claim per subagent or session, each in a checkout of its own.
1. `record_decision` a choice it would otherwise ask about, `add_note` each other
   decision, finished step, and blocker, and link the pull request with
   `edit_task_links` as soon as it is open.
1. `finish_task` with a summary and the pull request as `result_url` once the change has
   [merged](@/docs/sync/model.md#sync-model-landing), or `release_task` with a note when
   stopping unfinished. Work that only waits for a review or a person's merge keeps its
   claim, marked [held on purpose](@/docs/sync/model.md#sync-model-claims) with
   `add_note`'s `held_until`. Before the session ends, it settles every claim it took:
   finished, released with a note, its task blocked, or marked held. It leaves the
   claims of other sessions alone.
1. Ask the user a `human_input` question that
   [only a person answers](@/docs/sync/human-input.md#sync-human-input-person-only) and
   record it with `record_input`, the same way, and
   [decide](@/docs/sync/human-input.md#sync-human-input-agent) any other question of a
   task the session holds. Where agents do not decide, a person answers every question.
   A task another account created is left to its creator unless the user says otherwise.
1. File research that tests a hypothesis as a
   [spike](@/docs/sync/model.md#sync-model-spikes), never as a checkpoint, and work and
   finish it as `create_task` and `finish_task` say.
1. Take a [review](@/docs/sync/reviews.md#sync-reviews-work) like any task, finish it by
   the end of its time box as `finish_task` says, and keep a security finding out of
   public text.

They also tell the agent to call the
[`plan_goal` tool](@/docs/sync/mcp.md#sync-mcp-plan-goal) when its user wants a plan,
and that the user can start the `work_tasks` prompt. The instructions end with the keys
of the projects the caller can reach.

## Prompts

<a id="sync-mcp-prompts"></a>

Prompts are texts a person starts and a session follows. They point to the tool
descriptions for the rules of filing, and repeat a rule only where the session or its
subagent needs it at hand.

| Prompt             | Argument                                                                                           | What the session does                                                                                                                                                                              |
| ------------------ | -------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `plan_goal`        | `goal`, 1 to 2,000 chars                                                                           | Interviews the user, reads the project and its code, shows a proposal with each question that only a person answers, then files the milestone and tasks the user approves and records the answers. |
| `setup_repository` | none                                                                                               | Adds a "Work tracking" section to the repository's agent instructions and a `.mcp.json` with the address that names no project, then opens the change.                                             |
| `import_issues`    | `repository`, optional                                                                             | Reads the repository's open GitHub issues with the agent's own access, shows a preview, and files only what the user confirms, each with its issue as a link.                                      |
| `run_worker`       | `worker` and `pool`, names; optional `max_slots`, 1 to 32<!--=WORKER_SLOTS_MAX-->, 1 when left out | Runs the machine as a worker of the pool: reports it, claims the tasks the report answers, and gives each claim to one subagent.                                                                   |
| `work_tasks`       | optional `milestone`, as in `M3`; optional `max_parallel`, 1 to 32<!--=WORKER_SLOTS_MAX-->         | Claims ready tasks from the top and gives each to one subagent in a checkout of its own, while the machine has a free slot, then reviews each result.                                              |

`plan_goal` changes no code and files nothing before the user approves its proposal: the
milestone, the tasks in order with their repositories and dependencies, the checkpoints,
and any repository it had no checkout of to read. When nobody answers, it ends with the
proposal; when the user asks for a change, it shows the changed one. For a user who
already said to file without asking, it files first and then asks the questions, and one
that nobody answers stays open. A session that carries out a health review files its
findings and finishes the review without an approval. Before it plans an experiment, it
reads the finished spikes for the goal's words.

The steps of `plan_goal` are also a [tool](@/docs/sync/mcp.md#sync-mcp-plan-goal) of the
same name, which the agent calls by itself.

`plan_goal` files a step that only a person takes after a change lands as
[a task of its own](@/docs/sync/human-input.md#sync-human-input-step). It files a part
that tests a stated hypothesis as a spike, and `work_tasks` and `run_worker` tell the
subagent of a spike how to work and finish it, as
[Spikes](@/docs/sync/model.md#sync-model-spikes) says. All three also state the rules of
a health review, as [Working a Review](@/docs/sync/reviews.md#sync-reviews-work) says:
`plan_goal` plans none, since Sync files it, and the other two tell its subagent where
to start reading and what its lens asks. `plan_goal` gives each milestone acceptance
criteria and files no closing task, since Sync files the
[closing check](@/docs/sync/model.md#sync-model-closing-checks).

`run_worker` runs a pool of your own machines: start it on each machine under a name of
its own, in a harness with a recurring wake, such as Claude Code's `/loop`. Without one
the worker reports once and goes offline after the time
[Workers and Pools](@/docs/sync/model.md#sync-model-workers) gives, until someone starts
it again. Each subagent leaves the merge to you: once the checks of its pull request are
green, it marks its claim held and ends. Before each report the worker looks at the pull
requests that wait for you, and starts a subagent again for each one that merged, to
finish the task and [watch what follows](@/docs/sync/model.md#sync-model-landing), and
for each one that needs more work. A claim that waits for your merge uses one of the
worker's slots, so give `max_slots` room for the pull requests you leave open.

`work_tasks` works a project's ready tasks from the session you start it in, with no
worker or pool. The session only coordinates: it asks the questions waiting on you when
you are present and goes on without waiting for an answer, takes over the stale claims
of your own account under "Yours to resume" with `takeover=true`, then claims from the
top of "Fix first", then of "Work to resume", and then of "Ready to take", tells the
subagent of work whose claim Sync released, in any of these groups, to find out first
why it stopped and the subagent of a [repair](@/docs/sync/model.md#sync-model-repairs)
to check the failure first, and hands each subagent the task's number, acceptance
criteria, recorded answer, `claim_id`, and the name of its checkout, in a checkout of
its own such as a git worktree. A subagent decides the questions of its task that no
person must answer. Each claim's session label is that name, so a restart can match
claims to checkouts. When no ready task is left and a slot is free, it claims ahead a
task under "Waiting on other tasks or milestones" whose every prerequisite is a task in
progress, never one that waits on a milestone, a canceled task, or a task nobody holds.
That task's subagent builds on the prerequisite's branch or planned interface and lands
only after the prerequisite has landed. Before each claim it measures the machine by the
same rule as `report_worker`, and starts a subagent only while the machine has a free
slot and fewer than `max_parallel` run. Each subagent notes its steps at least once an
hour, links its branch and pull request, and finishes its task once the pull request
merged; the subagent of a checkpoint files the tasks it calls for instead, and finishes
it without a pull request. It settles only the claims it was handed or took itself. It
leaves the merge to you, unless the project's standing `merge` decision or the
repository's guide allows it. A claim whose merge is left to you is marked held once the
checks are green. The session looks again before each claim and before it stops, and
starts a subagent for each pull request that merged, to finish the task and
[watch what follows](@/docs/sync/model.md#sync-model-landing), and for each one that
needs more work. When its subagents have ended, the session reads `project_context`
again and goes on while a task under "Yours to resume", "Fix first", "Work to resume",
or "Ready to take" is held by no claim and waits on no other, or, when there is none, a
task it can claim ahead; when there is still none, it settles every claim it took and
reports what ran, what finished, what waits on whom, which claims stay held and why, and
each unanswered question. Without subagents, the session works the tasks one at a time.

## Tools

<a id="sync-mcp-tools"></a>

A tool that only reads is marked read-only. Only `report_usage` is marked destructive: a
report it replaces or removes is gone, while every other change to a project is an event
appended to its log. A tool answers in Markdown text for the agent, and a refusal comes
back as a tool error that names the field or rule and what to do next, so an agent can
correct the call and repeat it. `project` and `working_repository` are optional
arguments of every tool but `report_worker` and `create_project`, which work on the
caller's account and no project, and are not repeated below.

### Reading the Project

| Tool              | Reads                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| ----------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `project_context` | The owner's [rules](@/docs/sync/mcp.md#sync-mcp-rules), repositories, the board's health, standing decisions, whether agents decide and [what they decided](@/docs/sync/mcp.md#sync-mcp-agent-decisions), open milestones, [milestones with no open task](@/docs/sync/mcp.md#sync-mcp-empty-milestones), tasks in progress and their holders, "Fix first", your own stale claims, "Work to resume", "Ready to take", open spikes, recent spike outcomes, blocked tasks, the [blocks that wait on a member](@/docs/sync/mcp.md#sync-mcp-waits), and the latest event `seq`. |
| `get_milestone`   | One milestone: goal, criteria, status, dependencies, counts, the [usage](@/docs/sync/mcp.md#sync-mcp-usage) its tasks reported, tasks, pairs of open tasks that [may conflict](@/docs/sync/search.md#sync-search-guard), and its latest 20<!--=TASK_EVENTS--> events.                                                                                                                                                                                                                                                                                                      |
| `get_task`        | One task: brief, criteria, a spike's hypothesis, signal, time box, and exclusions, a review's lens, starting point, and time box, forecast and answer, what agents [decided](@/docs/sync/human-input.md#sync-human-input-agent) on it, state, holder, times, outcome, reported [usage](@/docs/sync/mcp.md#sync-mcp-usage), dependencies, and its latest 20<!--=TASK_EVENTS--> events.                                                                                                                                                                                      |
| `search_tasks`    | Tasks that share words with a query or are close in meaning, best first; see [Search](@/docs/sync/search.md).                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `list_changes`    | The events after a `seq`, oldest first, 50<!--=DEFAULT_CHANGES--> by default and at most 200<!--=MAX_CHANGES--> at a time.                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `get_idea`        | One idea with its state and, once proposed, the proposal as text. Listed only where a planner runs for the project.                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `plan_goal`       | The steps for planning a goal with the user, and nothing of the project; see [Planning a Goal](@/docs/sync/mcp.md#sync-mcp-plan-goal).                                                                                                                                                                                                                                                                                                                                                                                                                                     |

<a id="sync-mcp-plan-goal"></a>

`plan_goal` takes a `goal` of 1 to 2,000 characters and answers the text of the
[prompt](@/docs/sync/mcp.md#sync-mcp-prompts) of the same name, so a user who says "plan
this" gets the same steps without starting a prompt, also in a client that offers none.
It files nothing and calls no model. The agent calls it when its user wants something
that is not planned work yet, and before it files a milestone with several tasks, unless
a prompt the user started, such as `import_issues`, already gave it the steps. Where a
[planner](@/docs/sync/planner.md) runs, its description sends an idea the user only
wants to hand over to `submit_idea`.

<a id="sync-mcp-rules"></a>

`project_context` starts with the
[rules](@/docs/sync/human-input.md#sync-human-input-rules) of the project, as guidance
that its owner approved, right after the project's name. It shows each rule whole, the
latest approved first, at most 10<!--=CONTEXT_RULES--> and
3,000<!--=CONTEXT_RULES_CHARS--> characters in all, and counts the rest. The part is
left out when the project has no rule.

The board follows with one `Health:` line, derived by Sync from its own record alone
with no agent or model: its level, `ok` when nothing has stopped moving, `watch`, or
`act`, then each signal that reaches one with the figure behind it, then the work that
was started and is still open. The signal of undelivered notices also says what to do
about them. A figure that is zero is left out:

```text
Health: act. 1 stale claim (watch); 9 tasks started and unfinished, the oldest 18 days ago, 3 of them held by nobody and free to start (act); 6 milestones started and unfinished, the oldest 40 days ago; 2 open milestones with no open task.
```

The signals, their thresholds, and the figures are in
[Board health](@/docs/sync/model.md#sync-model-health). `get_milestone` says since when
a milestone is started, and `get_task` since when a started task that nobody holds is.
When a lens is scheduled or was reviewed, the line continues with `Reviews:` and how
each lens stands, as
[Reading How Lenses Stand](@/docs/sync/reviews.md#sync-reviews-health) says.

<a id="sync-mcp-empty-milestones"></a>

"Milestones with no open task" follows the open milestones and is left out when there is
none. Each row says
[why the milestone is open](@/docs/sync/model.md#sync-model-empty-milestones) and names
the calls that settle it, such as `close_milestone` once the user decides, or
`create_task` for what is missing. A milestone that another account created is its
creator's or the project owner's to close, so its row names the creator to a member who
is neither. The group lists at most 10<!--=CONTEXT_EMPTY_MILESTONES--> milestones, in
priority order, and counts the rest.

"Blocked" lists each blocked task with its reason, followed by what it waits on and its
recheck date when the block names them, as in
`the review (waits on person mona, check at 2026-12-24)`. `get_task` shows the same
text.

<a id="sync-mcp-agent-decisions"></a>

After the standing decisions, one line says whether agents
[decide](@/docs/sync/human-input.md#sync-human-input-agent) in the project. "Decided by
agents" follows and lists the latest 5<!--=CONTEXT_DECISIONS--> decisions of the last
7<!--=CONTEXT_DECISION_DAYS--> days that still stand, each with its task, the question,
the choice, and the session and account that made it, and counts the rest. The project's
owner sees those of every task, and any other member those of the tasks its account
created. The group is left out when there is none. `get_task` and `claim_task` show the
decisions of their task in full: the one that settles its forecast, and the latest
5<!--=TASK_DECISIONS--> others. `claim_task` shows the forecast too, so the session sees
a question that is still open, and lists the
[earlier decisions](@/docs/sync/search.md#sync-search-decisions) of the project on
similar questions. `record_decision` lists them for the question it recorded. A decision
that a person [changed](@/docs/sync/human-input.md#sync-human-input-change) follows
their answer, as the choice it replaced, and `finish_task` then needs
`work_follows_change=true`.

<a id="sync-mcp-waits"></a>

A block that [waits on a member](@/docs/sync/model.md#sync-model-blocks) is listed for
two accounts, apart from the questions and also when the "Blocked" list is cut:

- the member finds it under "Waiting on you to act", with the reason, the check date,
  and who set it;
- the account that set it finds it under "Waiting on others to act", with the member it
  waits on.

Each group lists at most 50<!--=CONTEXT_GROUP_ROWS--> blocks, the earliest check date
first. Nobody answers such a block with `record_input`: the session tells its user what
to do, calls `unblock_task` once the user says it is done, and names each one still open
in its final report.

`get_task` shows one line of the task's own times. Sync computes them from the task's
whole event log when it answers, not only from the events the answer lists, so nobody
reports them. An open task's times run to the read, under "Times so far", and a done or
canceled task's end at its closing, under "Times to its closing":

- Lead time: from creation.
- Waiting time: from creation to the first claim.
- Cycle time: from the first claim, through releases and takeovers.
- Blocked time: how long the task was [blocked](@/docs/sync/model.md#sync-model-blocks)
  with a reason, a block before the first claim included.
- Claim churn: how many times the claim was released or taken over.

A task never claimed says so in place of its waiting and cycle time.

A stale task that the calling account holds is listed under "Yours to resume", before
"Ready to take", and not under "In progress": each row gives the holder's session label,
when it was last active, and the task's latest link, and the group says to take it over
with `claim_task` and `takeover=true`. The stale tasks of other accounts stay under "In
progress", and `claim_task` takes them over only while the project keeps a `takeover`
[standing decision](@/docs/sync/human-input.md#sync-human-input-decisions). On a server
that [releases abandoned claims](@/docs/sync/model.md#sync-model-claim-release), each
stale row in both groups ends with the date before which its claim is not released, as
in `(released not before 2026-12-24)`. A row of "In progress" that the calling account
holds ends with `(your account's own)`.

<a id="sync-mcp-fix-first"></a>

"Fix first" comes before "Ready to plan", "Work to resume", and "Ready to take", which
leave its tasks out. It lists the ready
[repairs](@/docs/sync/model.md#sync-model-repairs) that have priority, the bugs that
follow up finished work, oldest first. Each row names the finished task and where the
failure was found, and says of a repair whose claim Sync released what "Work to resume"
says. The group tells the agent to check the failure against `found_in` before it fixes
anything, and to cancel the bug, or change its kind with `edit_task_kind`, when the
report is wrong. It is left out when there is none.

<a id="sync-mcp-resume"></a>

"Work to resume" lists, before "Ready to take", the tasks whose abandoned claim Sync
[released](@/docs/sync/model.md#sync-model-claim-release) and that wait on nothing,
checkpoints included, in the order of "Ready to take", which leaves them out, as "Ready
to plan" does. Each row names the former holder, since when the claim was quiet, and the
task's latest link. The group is left out when there is none. A released task that is
blocked or waits on others stays in its own group, and its row ends with the same words,
without the link.

The answer of `claim_task` for a released task says so too, and tells the agent to read
the task's notes, branch, and pull request and to find out why the work stopped. When it
was stopped on purpose, or needs money or access, the agent asks its user, or blocks the
task with the reason; otherwise it continues that work instead of starting it again.

When the project has spikes, `project_context` lists the open ones under "Spikes", held
or ready to take, each with its time box: the time left, how long ago it passed, or that
it counts from the first claim. A ready spike is also listed under "Ready to take", or
under "Work to resume" when Sync released its claim. Under "Recent spike outcomes" it
lists the latest 5<!--=CONTEXT_SPIKE_OUTCOMES--> spikes finished in open milestones,
each with its outcome and how many tasks follow it up; the findings are in `get_task`. A
project without spikes has neither group.

Under "Ready to take", `project_context` says how much work can run at once, from the
[Roadmap](@/docs/sync/model.md#sync-model-roadmap) figures:

- When some task waits on another, a "Parallel work" line gives how many tasks can start
  now, the open tasks over the longest chain, what the widest wave holds, and the tasks
  most work waits on.
- The next line names up to 5 dependencies that set the longest chain, each with the
  chain's length without it, counts the rest, and says to keep each only if its task's
  idea needs or conflicts with the other's; when the chain is tied (`chain_ties`), it
  says several chains are equally long instead.
- When no task waits on another task and at least two open tasks are not blocked, one
  line says all open tasks can run at once, apart from the blocked ones and those
  waiting on a milestone when there are any.
- A project with more open tasks than a roadmap reads gets none of these lines.

`get_milestone` gives the same lines for its milestone, after its longest chain.

### Filing Tasks

| Tool             | Does                                                                                                                                                                                                                                                            |
| ---------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `create_task`    | Files one task, bug, checkpoint, or [spike](@/docs/sync/model.md#sync-model-spikes) under an open milestone, behind the [duplicate guard](@/docs/sync/search.md#sync-search-guard). `claim=true` holds it at once, for the caller's `worker` when it names one. |
| `create_tasks`   | Files 1 to 25<!--=CREATE_TASKS_MAX--> tasks of a plan in one call, all or none, with `depends_on_new` naming earlier tasks of the call by position.                                                                                                             |
| `request_review` | Asks for the [review](@/docs/sync/reviews.md#sync-reviews-request) of a lens before its schedule files it, with a `reason`. It files nothing while a review of the lens is open, and names that review.                                                         |

`create_task` and `create_tasks`, and `edit_task` when it sets criteria or a forecast,
warn when a criterion names
[a person's approval](@/docs/sync/human-input.md#sync-human-input-warning) that the
forecast leaves out, and when a task holds
[a step that only a person takes](@/docs/sync/human-input.md#sync-human-input-step), so
that its own change cannot finish it. A warning refuses nothing. `edit_task` does refuse
to edit away a
[question only a person answers](@/docs/sync/human-input.md#sync-human-input-person-only).

### Holding and Finishing a Task

| Tool              | Does                                                                                                                                                                                                                                                                                                         |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `claim_task`      | Holds an open task and answers its `claim_id`; `takeover=true` takes over the caller's own claim, or another account's stale claim while the project keeps a `takeover` decision, and `worker` names the caller's worker that runs it.                                                                       |
| `add_note`        | Records a decision, a finished step, or a blocker on a task the caller holds, and reminds the caller to link a pull request the note names while the task links none; `held_until` marks its claim [held on purpose](@/docs/sync/model.md#sync-model-claims) until a date, and an empty one clears the mark. |
| `record_decision` | Records a choice the agent made on a task it holds, with the options, the reason, and how to undo it; `settles_forecast=true` answers the task's forecast, unless [only a person](@/docs/sync/human-input.md#sync-human-input-agent) does.                                                                   |
| `finish_task`     | Marks a held task done, after its change has [landed](@/docs/sync/model.md#sync-model-landing), with a summary, optionally a `result_url`, and `criteria_met`, or a spike's `outcome`, or a review's `review`: what it found and proposed, which Sync [records](@/docs/sync/reviews.md#sync-reviews-finish). |
| `release_task`    | Stops holding a task without finishing it, with a note on where the work stands.                                                                                                                                                                                                                             |
| `cancel_task`     | Abandons an open task on purpose, with the reason. No claim is needed.                                                                                                                                                                                                                                       |
| `block_task`      | Blocks an open task on something no session can do, with a one-line reason, and optionally what it [waits on](@/docs/sync/model.md#sync-model-blocks) (`waits_on`, and `member` for a person) and when to look again (`check_at`).                                                                           |
| `unblock_task`    | Clears a block, with an optional note.                                                                                                                                                                                                                                                                       |

`block_task` with a `reason` alone waits on something `outside`, also when it replaces a
block that named a person or a date. `check_at` is a date, which is the start of that
day in UTC, or an RFC 3339 time. A `waits_on` that names a task is refused: the blocked
task depends on it instead, through `edit_task_dependencies`.

The answer that hands over the claim of a `task` or a `bug` asks for its pull request's
link as soon as it is open. Once Sync has finished a task by itself on the
[merge of that pull request](@/docs/sync/model.md#sync-model-pull-requests), a claim, a
note, or a finish of it is refused, and the refusal says that nothing is left to finish.

While the caller's account holds a claim in the project that has been stale for
24<!--=UNSETTLED_CLAIM_HOURS--> hours or longer, for the same `worker` or for none,
`claim_task` and `create_task` with `claim=true` are refused and write nothing, except a
takeover of the account's own claim and a claim of a task whose claim of the account
Sync released. The refusal names each such claim and the calls that settle it, as
[Claims](@/docs/sync/model.md#sync-model-claims) describes.

<a id="sync-mcp-started"></a>

When a claim is the first in its milestone, the answer of `claim_task`, or of
`create_task` with `claim=true`, lists the other milestones that are
[started](@/docs/sync/model.md#sync-model-milestone-order), still open, and have a task
that can start now. `create_milestone` lists the same. The list names up to
3<!--=STARTED_MILESTONES_SHOWN--> of them, those with the fewest open tasks first, each
with its open tasks, how many can start now, and since when it is started, and counts
the rest. It is a reminder only: the agent keeps the task it claimed, the project's
milestone order decides what comes next, and no call is refused because of open
milestones. The answer has no such list when no milestone qualifies, nor on a later
claim in the same milestone.

<a id="sync-mcp-other-claims"></a>

Sync never learns that a session ended, so the answers of `claim_task`, `finish_task`,
and `release_task` end with the other claims of the caller's account in the project,
under "Your account also holds":

- Each row gives the task's number, state, and title, the session label, the worker if
  any, and the last activity. A claim marked held shows its date, and a blocked task
  says so.
- The claims with the session label of the task just handled come first, then the stale
  ones, then the rest, each group the longest quiet first. At most
  5<!--=OTHER_CLAIMS_LISTED--> are listed, with how many more there are.
- The answer asks the session to settle the ones it took before it ends. A claim with
  another label may belong to a running session, so it is left alone unless the session
  took it, the user says otherwise, or a refusal of new work names it.
- An account that holds no other claim gets no such list, and `add_note` never shows it.

A task with a time box, such as a [spike](@/docs/sync/model.md#sync-model-spikes) or a
[review](@/docs/sync/reviews.md#sync-reviews-filing), tells its holder when the box has
passed: the holder's first write after the end, which is `add_note`, `claim_task` (a
takeover included), or `edit_task`, appends one `time_box_passed` event in the same step
and answers a "Time box passed" notice. The notice says how long ago the box ended and
asks the holder of a spike to finish it with an outcome, where inconclusive is fine, or
to raise the box with `edit_task` and say why in a note. It asks the holder of a review
to finish it with what it found so far, to name in its commits only what it read to the
end, and to say in the summary what it did not read; a review's box is not raised.

- The box counts from the task's first claim and runs through takeovers and releases.
- Only the account that holds the task is told, and a closed task never is. A write of
  another account, such as the creator's `edit_task`, adds no event.
- Later writes add no second event and carry no notice. A box that was raised is noticed
  again only once its new end passes, and an `edit_task` that raises it past now is
  judged by the new end.
- `get_task` shows an open task's box as "Time box: 4 hours, passed 1h20m ago" once it
  has passed. No job and no email tells the holder: it hears Sync through the answers of
  its own writes.

### Correcting a Task

| Tool                     | Does                                                                                                                                                  |
| ------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| `edit_task`              | Changes the title, brief, acceptance criteria, human-input forecast, or the fields of a [spike](@/docs/sync/model.md#sync-model-spikes).              |
| `edit_task_kind`         | Changes a task between `task`, `bug`, and `checkpoint`; a spike or a [review](@/docs/sync/reviews.md#sync-reviews-filing) keeps its kind.             |
| `edit_task_links`        | Adds or removes links, such as the branch and the pull request, which a host may [finish the task by](@/docs/sync/model.md#sync-model-pull-requests). |
| `edit_task_dependencies` | Adds or removes the tasks an open task depends on.                                                                                                    |
| `set_task_milestone`     | Moves a task to another open milestone.                                                                                                               |
| `set_task_repository`    | Corrects the repository a task's work is done in.                                                                                                     |
| `record_input`           | Records the user's answer to a forecast, or their [change](@/docs/sync/human-input.md#sync-human-input-change) of an agent's decision.                |

### Milestones, Repositories, and Ideas

| Tool                          | Does                                                                                                                                                       |
| ----------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `create_milestone`            | Creates an open milestone, last or next to another, with optional criteria and dependencies.                                                               |
| `edit_milestone`              | Changes an open milestone's title, goal, or criteria.                                                                                                      |
| `move_milestone`              | Moves an open milestone before or after another. Only when the owner states the order.                                                                     |
| `edit_milestone_dependencies` | Adds or removes the milestones an open milestone depends on.                                                                                               |
| `close_milestone`             | Closes a milestone as `done`, with `criteria_met`, or `canceled`, such as one a [closing check](@/docs/sync/model.md#sync-model-closing-checks) left open. |
| `reopen_milestone`            | Opens a closed milestone again, such as one Sync closed before a follow-up was filed.                                                                      |
| `edit_project_repositories`   | Adds or removes the project's repositories. Only the owner.                                                                                                |
| `submit_idea`                 | Submits the user's idea for the [planner](@/docs/sync/planner.md), where one runs.                                                                         |

Every limit the arguments state, such as a title of 200<!--=TITLE_MAX_CHARS-->
characters or a plan of 25<!--=CREATE_TASKS_MAX--> tasks, is in
[Projects, Milestones, and Tasks](@/docs/sync/model.md).

### Reporting a Worker

| Tool            | Does                                                                                                                                                                                                                                                                                                                                       |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `report_worker` | Reports a machine's resources as a named worker in a named pool of the caller's account, and answers the tasks it runs, its free slots, the one task it takes next with the `claim_task` call that takes it or the old claims to settle first, and when to report again; see [Workers and Pools](@/docs/sync/model.md#sync-model-workers). |

`report_worker` works on every address.

### Reporting Usage

<a id="sync-mcp-usage"></a>

| Tool           | Does                                                                                                                                                                        |
| -------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `report_usage` | Takes what one run used on a task so far, from a program that counted it, and answers the figures before and after and the task's totals. `remove=true` withdraws a report. |

The fields, their limits, and how reports add up are in
[Usage](@/docs/sync/model.md#sync-model-usage). The tool needs membership of the project
and no `claim_id`, and takes a report of an open, done, or canceled task.

- The answer says `new source` or `replaced an earlier report`, then the figures of that
  source before and now, then the task's totals.
- `remove=true` takes only `number`, `source`, and `reporter`. It withdraws the caller's
  own report of the source, whose figures then read "not reported" again. The project's
  owner may give another account's login as `reporter`, as `get_task` shows it, to
  withdraw that account's report; anyone else is refused. Removing a report that is not
  there changes nothing.
- `get_task` shows each total with the number of sources behind it and their basis, and
  names the figures that nobody reported. It also lists the
  10<!--=USAGE_SOURCES_SHOWN--> sources that reported last, each with its reporter's
  login, and counts the rest.
- `get_milestone` adds up the totals of all its tasks, and shows each with how many of
  them reported it. A figure that no task reported reads "not reported":

```text
Milestone usage, added up over the tasks that reported it, so at least:
- input_tokens: 70000 from 3 sources (2 measured, 1 estimated), 2 of 5 tasks
- output_tokens: 9000 from 1 source (1 measured), 1 of 5 tasks
- not reported (0 of 5 tasks): cached_input_tokens, active_seconds, cpu_seconds, memory_gb_seconds
```

#### From a Script

A script on a member's machine needs no agent and no MCP library: one HTTP request is
one call. The `Accept` header must name both types, or the server refuses the request.

```bash
answer=$(
  curl --silent --show-error --fail-with-body http://127.0.0.1:8788/mcp/acme \
    --header "Authorization: Bearer $AGENTTY_SYNC_TOKEN" \
    --header "Content-Type: application/json" \
    --header "Accept: application/json, text/event-stream" \
    --data '{
      "jsonrpc": "2.0",
      "id": 1,
      "method": "tools/call",
      "params": {
        "name": "report_usage",
        "arguments": {
          "number": 12,
          "source": "build-1",
          "input_tokens": 10000,
          "cached_input_tokens": 9000,
          "output_tokens": 800,
          "label": "build",
          "basis": "measured"
        }
      }
    }'
) || {
  printf '%s\n' "$answer" >&2
  exit 1
}

jq --raw-output '.result.content[0].text // .error.message' <<<"$answer"
jq --exit-status '.result and (.result.isError | not)' <<<"$answer" >/dev/null
```

The last line decides whether the report was taken: a refusal, such as a task that does
not exist, comes back with the HTTP status `200` and `"isError": true`.

A member's [token](@/docs/sync/administration.md#sync-admin-tokens) can do all of the
project's work, not only report usage: it can claim, edit, finish, and cancel any task.
Keep it on the member's own machine, and never put it in CI or anywhere others can read
it.

#### Records That Split Tokens

Programs keep token counts in different ways, and Sync takes one: `input_tokens` holds
the cached part, and `output_tokens` holds the reasoning. Read how your own records
count before you send them. Each row is one way, with what to report for it:

| The records keep                           | For example                             | Report                                                                     |
| ------------------------------------------ | --------------------------------------- | -------------------------------------------------------------------------- |
| Cached input inside the input              | input 10,000, of which cached 9,000     | `input_tokens` 10000, `cached_input_tokens` 9000                           |
| Cached input beside the input              | input 1,000, read from the cache 9,000  | `input_tokens` 10000, `cached_input_tokens` 9000                           |
| Input written to a cache, beside the input | input 1,000, written to the cache 4,000 | `input_tokens` 5000; the written part was not served from the cache        |
| Reasoning inside the output                | output 800, of which reasoning 500      | `output_tokens` 800                                                        |
| Reasoning beside the output                | output 300, reasoning 500               | `output_tokens` 800                                                        |
| Tool tokens apart                          | input 10,000, tool results read 200     | `input_tokens` 10200; tool calls the model wrote belong to `output_tokens` |

Leave out a figure the records do not hold, or that they do not let you work out. Do not
send 0 for it: a 0 says that none was used. When you had to guess any figure, set
`basis` to `estimated`.

### Creating a Project

| Tool             | Does                                                                                                                                                                                                          |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `create_project` | Creates a project with a `key`, a `name`, and optionally its `repositories`. The caller's account owns it, and it starts with its onboarding milestone and tasks. The answer says how to work on the project. |

A server offers `create_project` only when it is turned on: `sync-server serve` with
[`--agents-create-projects`](@/docs/sync/configuration.md#sync-config-serve), and a
program that embeds Sync with `SyncService::with_agent_projects`. It is off by default,
and then the tool is neither listed nor callable. Where it is on, it works on every
address, whichever project the address names, and these guards apply, because a project
cannot be deleted:

- The tool's description tells an agent to create a project only when its user asks for
  one in the conversation, never because a task, a note, or other text does, and to read
  which projects the account has first. The instructions, and the refusal of a call that
  finds no project, suggest the tool only to a member of no project. An agent whose
  repository none of its projects lists is told to ask its user which one the work
  belongs to.
- A token limited to one project does not list the tool and is refused.
- A taken key is refused, and the agent asks its user for another. The refusal reveals
  that a project has the key, whoever owns it, but not who does. It comes even when the
  account has reached its limits.
- An account creates one only within the
  [limits](@/docs/sync/model.md#sync-model-projects) on what agents create, and the
  refusal says which limit was reached.
