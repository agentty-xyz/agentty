+++
title = "Human Input and Standing Decisions"
description = "How a Sync task forecasts the input it needs, which questions the agent decides and which only a person answers, and how a project owner answers a topic in advance or guides later decisions with a rule."
weight = 3
[extra]
api_reference = true
api_constants = [ "crates/ag-sync-types/src/limit.rs"]
+++

<a id="sync-human-input"></a> Some work cannot go on until a person decides, grants
access, or approves. Sync makes that visible before a session starts: a task forecasts
the input it needs, the agent that holds the task decides what no person must answer, a
session asks the person it works for the rest and records the answer, and the owner can
answer a whole class of questions once as a standing decision, or guide later decisions
with a rule.

<!-- more -->

## Forecasts

<a id="sync-human-input-forecast"></a>

Every task, bug, and spike names a `human_input` forecast when it is filed. A checkpoint
may leave it out. `{ "level": "none" }` says that no person's input is needed.

| Field   | Values                                                                        |
| ------- | ----------------------------------------------------------------------------- |
| `level` | `none`, `likely`, `certain`, or `required`                                    |
| `kind`  | `decision`, `access`, `manual_action`, or `approval`                          |
| `when`  | `before_start`, `mid_work`, or `at_landing`                                   |
| `what`  | One line of plain text, 1 to 200<!--=HUMAN_INPUT_WHAT_MAX_CHARS--> characters |
| `topic` | Optional: one of the [topics](#sync-human-input-decisions) below              |

Every level but `none` needs `kind`, `when`, and `what`, and `none` takes none of the
four. A `required` forecast is due `before_start` or `at_landing`, never `mid_work`:
forecast mid-work input as `certain`, or file it as a task of its own.

A `required` forecast gates the task until an answer is recorded:

- Due `before_start`, it refuses a claim, and `project_context` lists the task as
  blocked on a person.
- Due `at_landing`, it lets a session claim the task and refuses to finish it. Sync does
  not see the merge coming, so the session gets the answer first: it leaves the pull
  request unmerged until the answer is recorded, then lands it and finishes the task
  [after the merge](@/docs/sync/model.md#sync-model-landing).

A forecast of any other level never refuses anything: it tells the next session what to
expect. Use `required` only when a person insists on answering, or when the choice
cannot be undone. `edit_task` corrects a forecast on an open task, within the limits
that protect a [question only a person answers](#sync-human-input-person-only).

<a id="sync-human-input-warning"></a>

`create_task`, `create_tasks`, and `edit_task` warn, and never refuse, when a task's
acceptance criteria name a person's confirmation or approval while its forecast is left
out, is `none`, or is one that no [person must answer](#sync-human-input-person-only),
such as a `certain` `approval`: the answer names the criteria by number. The warning is
not a gate, so a person must still be asked.

A criterion is named when it has either of these:

- A person word (`owner`, `maintainer`, `person`, or `human`), then a form of `confirm`,
  `approve`, or `agree`, such as "the owner confirms" or "the maintainer's agreement".
  Up to two helper words, such as `has`, `must`, `will`, or `gives`, may stand between
  them. Any other word may not, so "the owner can approve a request" does not warn.
- A form of `confirm`, `approve`, or `agree`, then `by` or `from` and a person word,
  such as "approved by the project owner". `agreed` and `agreement` also take `with` or
  `of`, such as "agreed with the maintainer", and `approval` and `confirmation` also
  take `of`.

A criterion that waives the person does not warn, such as "without the owner's approval"
or "the owner's approval is not required". A negation of anything else, or in another
clause, still warns, such as "the owner confirms that no app is planned" or "does not
land without the owner's approval". "Tests confirm the owner is set", whose subject is
no person, and "the owner confirmation dialog", which names a part of a page, do not
warn.

`edit_task` warns only when it sets criteria or a forecast, and not once the task's
question has its answer. `plan_goal` forecasts such a task as `required`, since an agent
may decide an approval of another level. The same holds for the gate of an experiment or
a change of direction: its checkpoint asks a `required` decision.

## Questions Only a Person Answers

<a id="sync-human-input-person-only"></a>

A forecast above `none` needs a person when any of these holds:

- Its `kind` is `access` or `manual_action`.
- Its `topic` is `data_deletion`, `spending`, `release`, or `public_api_break`.
- Its `level` is `required`.

The kind `approval` alone does not: a `likely` or `certain` `approval` with another
topic, or with none, is outside this set.

A session cannot edit that protection away. Until a person answers such a forecast,
`edit_task` refuses a change of its level, kind, or topic that would leave the set. It
also refuses a new topic that a [standing decision](#sync-human-input-decisions) may
answer, since the decision would then answer for the person. Of a `required` forecast it
changes only `what`, so a session cannot take back a raise to `required`. Correcting the
wording of `what` and raising the level always pass.

A person's answer, recorded with [`record_input`](#sync-human-input-record), is the way
out: after it, the forecast can change freely. It must answer the current question, so
an answer older than the latest change of the forecast does not count. Neither does a
standing decision's, which no person gave for this task.

Sync reads only the fields. It cannot tell when a question is filed with the wrong kind
or without its topic, so whoever files a task names both correctly.

## Questions the Agent Decides

<a id="sync-human-input-agent"></a>

Where [`agents_decide`](@/docs/sync/model.md#sync-model-decisions) is on, which it is
for every project until its owner turns it off, the agent that holds a task decides
every question that needs no person, an approval too. It calls `record_decision` with
`settles_forecast=true`, and nobody is asked:

| Argument           | Holds                                                                                                                         |
| ------------------ | ----------------------------------------------------------------------------------------------------------------------------- |
| `options`          | What it chose from: 2<!--=DECISION_OPTIONS_MIN--> to 5<!--=DECISION_OPTIONS_MAX--> texts                                      |
| `choice`           | One of the options                                                                                                            |
| `reason`           | Why                                                                                                                           |
| `undo`             | How to undo the choice                                                                                                        |
| `settles_forecast` | Whether the choice answers the task's forecast, whose question and topic are then taken                                       |
| `question`         | The agent's own question, when the choice settles no forecast                                                                 |
| `topic`            | Optional: what the question is about. A topic a person always answers refuses the decision, whatever topic the forecast names |

The call is refused, and records nothing, when:

- the forecast needs a person, or the given `topic` always asks one;
- a person or a standing decision answered the forecast already;
- `agents_decide` is off;
- `undo` is missing. A choice that cannot be undone is a person's: the agent raises the
  forecast to `required` and asks;
- the `claim_id` does not hold the task.

Without `settles_forecast`, the call records a choice the agent would otherwise have
asked about and settles nothing. That works with `agents_decide` off too.

A decision is the agent's choice and never a person's answer. `get_task` and
`claim_task` show it in a block of its own, which names the session and the account and
gives the choice, the reason, and how to undo it. It applies to its task only and is
information, not permission. The project's owner or the task's creator can
[change it](#sync-human-input-change) at any time. The owner reads what agents decided
in a [daily digest](#sync-human-input-digest), and later tasks may see a decision among
the [earlier decisions](@/docs/sync/search.md#sync-search-decisions) on similar
questions.

While `agents_decide` is on, only the questions that need a person wait on one: in
"Waiting on you" and "Waiting on others", in the board's health, and in the count of a
project's list. When it is off, every unanswered question does, except one that an agent
settled before. Changing the question, kind, or topic of a settled forecast
[opens it again](@/docs/sync/model.md#sync-model-decisions).

## The Daily Digest of Decisions

<a id="sync-human-input-digest"></a>

Nobody is asked before an agent decides, so Sync tells the project's owner afterwards,
in at most one digest every 24<!--=DECISION_DIGEST_INTERVAL_HOURS--> hours. It goes out
through the notifier of the program that embeds Sync; `sync-server`
[has none](@/docs/sync/configuration.md#sync-config-serve).

- A digest is due 24<!--=DECISION_DIGEST_INTERVAL_HOURS--> hours after the first
  decision that no digest covers, and never sooner than that after the last one that was
  sent. When agents decided nothing, no digest goes out.
- It lists at most 20<!--=DECISION_DIGEST_LISTED--> decisions, the oldest first, and
  counts the rest. Each names its task, question, choice, reason, how to undo it, and
  the session.
- It says that agents decided these, that a person can
  [change](#sync-human-input-change) any of them, and that the owner can make one a
  [rule](#sync-human-input-rules). None of them needs an answer.
- Sync reads the decisions again right before each attempt. One that was replaced
  meanwhile, by another decision or a person's answer, is left out, and a digest with
  none left ends without a call.
- A failed attempt is tried again, like every other notice. A digest whose last attempt
  failed counts as an [undelivered notice](@/docs/sync/model.md#sync-model-health), and
  its decisions join the next digest, which the next decision starts.
- Any other ending counts as told, so no decision is listed again: the digest was sent,
  or the delivery skipped it because the owner has no address, opted out, or may not be
  told, or because it sends no digests.

A question that only a person answers never waits for a digest: the notice that a
`required` question is about to stop work goes out on its own.

## Changing What an Agent Decided

<a id="sync-human-input-change"></a>

The project's owner or the task's creator can change what an agent decided, at any time
and in any state of the task, and the work follows the change. The person tells a
session, which calls `record_input` with their words as `text`, the `seq` of the
decision as `decision`, and its own label as `session`. `get_task` shows the `seq` of
each decision.

- With `decision`, the call also works on a closed task and on one without a forecast.
  Without it, an answer to a forecast that an agent settled is the same change.
- `decision` names a decision that still stands: an agent's, or a person's earlier
  change of one. One that was replaced already is refused with the `seq` of the decision
  that stands, so a repeated call changes nothing twice.
- An answer stops standing when the task's forecast is edited afterwards, since the
  question changed. On an open task a plain answer then takes its place; on a closed
  one, file a follow-up.
- Any other member is refused, and so is a `text` that repeats the choice, with or
  without `decision`.

The answer becomes a `person` decision, ends the one it replaces, and, when that one
settled the forecast, becomes the task's recorded answer, all in one step. `get_task`
and `claim_task` show it first, as recorded by the session as the words of the account,
then the agent's choice, its reason, and how to undo it, and after a second change the
earlier answer too. Sync knows which account and session recorded the words, not who
said them, and says so when a session gave no label. It never shows a decision that
nobody changed as approved.

What the change does depends on the task:

| Task     | Effect                                                                                                                                                                                                                                              |
| -------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Open     | `finish_task` is refused, and prints the new answer, until the call says with `work_follows_change=true` that the work follows it. A [merge](@/docs/sync/model.md#sync-model-pull-requests) does not finish the task by itself and leaves its note. |
| Done     | Sync files one task that [follows it up](@/docs/sync/model.md#sync-model-tasks), in the same milestone, which it reopens when closed. Its brief holds the old choice, the new answer with its author, and how the agent said to undo the choice.    |
| Canceled | The change is only recorded.                                                                                                                                                                                                                        |

The task Sync files is ordinary work, not a bug, so it never comes under
["Fix first"](@/docs/sync/model.md#sync-model-repairs). A second change of a done task
files another one, whose brief names the earlier one as out of date while that is open.
Editing the forecast after a change does not lift the confirmation that `finish_task`
asks for. The confirmation covers every answer recorded until then, so the reply of
`finish_task` lists them.

An agent inside an Agentty session cannot confirm a change on the task its session
holds: Agentty finishes that task itself, without `work_follows_change`, and Sync
refuses it. Delete the session, which releases the task, and finish it from a session
that calls Sync directly.

## A Person's Step After Landing

<a id="sync-human-input-step"></a>

A task is finishable by its own change. A criterion that a session can check itself
after the change lands, such as "the page answers after the deploy", may stay. A step
that only a person takes after the landing, such as a button in a console, is a task of
its own: it depends on the task whose change it follows, and its forecast is a
`manual_action` due `before_start`, so whoever claims it knows that a person acts first.

`create_task`, `create_tasks`, and `edit_task` warn, and never refuse, when a task holds
such a step. The answer names what holds it and the two calls that split it off:
`edit_task` for the criteria and forecast, and `create_task` for the step. A task holds
one when it has either of these:

- A forecast above `none` of kind `manual_action` that is due `mid_work` or
  `at_landing`.
- A criterion in which a person performs an act, such as "the owner runs the migration",
  "once a maintainer has applied the stack", or "the stack is applied by the owner". The
  acts are to apply, deploy, dispatch, publish, rotate, run, and trigger, and those that
  a product offers as well: to click, delete, disable, enable, press, set, turn, and
  upload.

These do not warn:

- A deploy that names no person, such as "the page loads after the deploy".
- What a person may do in the product, or a case it handles: "the owner can set the
  schedule", "when the owner deletes a project, its tasks are gone".
- An act that a product offers as well, on no one thing, such as "the owner sets a
  schedule", or right after "after", "once", or "until", such as "once the owner has
  deleted the project, its page is gone". Any other act warns there too.
- An act that is denied or only mentioned, such as "the owner runs nothing by hand",
  "the deploy does not wait until the owner runs the migration", or "the list hides the
  keys the owner deleted".
- A person's confirmation or approval, which the
  [warning above](#sync-human-input-warning) covers. A criterion that both warnings fit
  gets only this one.
- The person's step itself, whose forecast is a `manual_action` due `before_start`.

`edit_task` warns only when it sets criteria or a forecast. `plan_goal` files a person's
step after a landing as its own task.

## Recording an Answer

<a id="sync-human-input-record"></a>

A session asks its own user each question that
[needs a person](#sync-human-input-person-only) in the conversation, through its
client's question tool, while the user is present. When the client has no question tool,
it asks in its reply. It then calls `record_input` with the user's words, 1 to
2,000<!--=HUMAN_INPUT_TEXT_MAX_CHARS--> characters of Markdown. It never answers for the
user, and a new answer replaces the one before. With `session`, the label of the
session, readers see which session recorded the words; without it, they see that the
session gave no label. A person's answer stays on the task and is kept as a
[decision](@/docs/sync/model.md#sync-model-decisions). It lifts the gate of a `required`
forecast, whatever the forecast became afterwards. A
[standing decision](#sync-human-input-decisions)'s answer holds only while the forecast
names the decision's topic.

A question holds only its own task, and only at its stage: a session claims the other
ready tasks without waiting for the answer and lists each unanswered question in its
final report. A `required` forecast due `before_start` refuses its own task's claim, and
one due `at_landing` its finish.

A session started with the [`plan_goal` prompt](@/docs/sync/mcp.md#sync-mcp-prompts)
asks the questions of the tasks it plans together with its proposal, before it files
them, and records the answers right after, so the user answers in one round. For a user
who already said to file without asking, it files first and asks afterwards.

By default a session asks only the user who created the task. `project_context` splits
the open questions into "Waiting on you", the tasks the caller's account created, and
"Waiting on others", which it leaves to their creators unless its user says otherwise. A
block that waits for the user to act is [no question](@/docs/sync/mcp.md#sync-mcp-waits)
and takes no answer. A session asks the questions of the project its work is in: one
that works in another project than its address's default reads that project's context
with `project=<key>` and leaves the default project's questions for a session that works
there. `claim_task` and `get_task` show the recorded answer, and a session follows it.

The server has no web pages, so `record_input` is the one way to answer. Unless it
[changes a decision](#sync-human-input-change), it is refused for a closed task and for
a task whose forecast is `none` or unset.

## Standing Decisions

<a id="sync-human-input-decisions"></a>

A standing decision is the owner's answer to every question of one topic in one project.
A forecast names its topic with `topic`:

| Topic              | The question is about                              | Standing decision |
| ------------------ | -------------------------------------------------- | ----------------- |
| `merge`            | A reviewed, green pull request lands               | Can be set        |
| `takeover`         | Another account's stale claim is taken over        | Can be set        |
| `dependency_bump`  | A pin moves or a dependency updates                | Can be set        |
| `data_deletion`    | Stored data that cannot be rebuilt is deleted      | Never             |
| `spending`         | Money is spent                                     | Never             |
| `release`          | A release, or a deploy outside the normal pipeline | Never             |
| `public_api_break` | A public interface changes incompatibly            | Never             |

A person always answers the last four, so no decision may be set for them, and
`project_context` says so. Deleting a cache, build output, or test data is not
`data_deletion`.

A decision holds Markdown text of up to 2,000<!--=STANDING_DECISION_TEXT_MAX_CHARS-->
characters. It answers every open task whose forecast is above `none`, names the
decision's topic, and has no answer yet, both those that exist when the decision is set
and those filed afterwards. The recorded answer is the decision's text, given by the
owner who set it, and the task's history says it came from the standing decision.

- The `takeover` decision also gates the claim itself: Sync cannot read its text, so the
  project keeping any `takeover` decision is what allows `claim_task` and `work_tasks`
  to take over another account's stale claim, and revoking it refuses them again. Your
  own account's claims never need it.
- A person's answer, or another decision's, is never replaced.
- Changing a decision re-records the new text on the tasks it answered.
- Revoking a decision withdraws its answers, so a person is asked again.
- Changing a forecast to another topic, to none, or to the level `none` withdraws the
  answer of the old topic's decision. The decision of the new topic, if the project
  keeps one, then answers the changed question; otherwise it is open again, for a person
  or, when [no person must answer it](#sync-human-input-agent), for the agent that holds
  the task. The reply of `edit_task` says what was withdrawn, and shows the answer a
  decision gives.

Only the project's owner sets or revokes a decision, with
[`sync-server decision`](@/docs/sync/administration.md#sync-admin-decisions).
`project_context` lists the decisions, so a session names the topic of a forecast and
leaves the question to the decision.

## Rules

<a id="sync-human-input-rules"></a>

A rule is guidance the project's owner approved for later work: a question and a text of
up to 300<!--=RULE_TEXT_MAX_CHARS--> characters, such as "Which library parses dates?"
with "Use the one the workspace already has." The owner writes it, or makes it from a
decision the project recorded and edits the text first.

A rule informs an agent and never answers for anybody. It settles no forecast, lifts no
gate, and allows no takeover, whatever its text says. Whether a rule fits a question is
the agent's judgment, so an agent that follows one still records its own decision, and a
question that [only a person answers](#sync-human-input-person-only) is still asked.

| Use                                                | When                                                                                                                                                        |
| -------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A [standing decision](#sync-human-input-decisions) | You want nobody asked again about `merge`, `takeover`, or `dependency_bump`. Sync answers every question of the topic with it, and its answer lifts a gate. |
| A rule                                             | You want agents to keep choosing a certain way on any other subject. Each agent reads it, judges whether it fits, and records the choice as its own.        |

- Agents read the live rules at the start of
  [`project_context`](@/docs/sync/mcp.md#sync-mcp-rules), and those on a similar
  question first among the
  [earlier decisions](@/docs/sync/search.md#sync-search-decisions).
- A project keeps at most 20<!--=RULES_MAX--> live rules. Replace or revoke one to make
  room for another; a replacement needs no free place.
- A rule takes the topic of the decision it is made from. A decision about a topic that
  a person always answers makes no rule. When the topic can hold a standing decision,
  the answer to the approval names it, since that may be what the owner wants.
- Replacing or revoking a rule ends it for agents at once. It stays in the project's
  history, and the log gets a `rule_set` or a `rule_revoked`. A replacement names its
  source anew.

Only the project's owner approves, replaces, or revokes a rule, with
[`sync-server decision rule`](@/docs/sync/administration.md#sync-admin-rules). No MCP
tool does: an agent acts with its user's token, so it could approve a text of its own.
