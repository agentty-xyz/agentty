+++
title = "Members, Tokens, and Operator Commands"
description = "How the operator of a self-hosted Sync adds members, issues and revokes tokens, creates projects, and decides on ideas, standing decisions, rules, and review schedules with the sync-server command."
weight = 9
[extra]
api_reference = true
api_constants = [ "crates/ag-sync-types/src/limit.rs", "crates/ag-sync/src/service.rs"]
+++

<a id="sync-admin"></a> The server has no web pages and no sign-in. The operator manages
who may use it with `sync-server` subcommands that open the store directly, act, print,
and exit. They are the only way to reach the roster, and they act as the owner of a
project where the owner would act.

<!-- more -->

## Common Behavior

<a id="sync-admin-common"></a>

- Every subcommand below takes [`--sqlite` or `--database-url`](@/docs/sync/stores.md)
  (or their `SYNC_SQLITE` and `SYNC_DATABASE_URL` variables) to name the store, which
  must be the one the server runs on. `--in-memory` is not accepted, because a store in
  another process's memory cannot be reached. The flags may come before or after the
  subcommand.
- `project`, `idea`, `decision`, and `review` also take `--json`, which prints one JSON
  document instead of tab-separated lines. `member` and `token` print tab-separated
  lines only.
- The answer goes to standard output, and logs go to standard error as JSON lines, so
  output is safe to pipe. A command that fails exits with a non-zero status and logs the
  reason, which never quotes a secret.
- A project is named by its key. Its owner is the member that created it, so no command
  repeats the owner after `project create`.

## Members

<a id="sync-admin-members"></a>

The roster is the set of people who may hold tokens. Each member has a login of 1 to
100<!--=LOGIN_MAX_CHARS--> ASCII letters, digits, hyphens, underscores, or dots, which
no other member holds in any letter case, and an identifier the store issues and never
reuses.

| Command                           | Does                                                                                                |
| --------------------------------- | --------------------------------------------------------------------------------------------------- |
| `sync-server member add LOGIN`    | Adds a member and prints `id`, a tab, and `login`.                                                  |
| `sync-server member list`         | Lists the members, the earliest added first.                                                        |
| `sync-server member remove LOGIN` | Removes a member and revokes its tokens. A member of a project stays until it is removed from each. |

A member on the roster is not yet on any project: add it to one as
[below](#sync-admin-projects).

## Tokens

<a id="sync-admin-tokens"></a>

A token is the bearer credential an agent sends to the
[MCP endpoint](@/docs/sync/mcp.md). It begins with `ags_` and holds 256 bits of
randomness, and it acts as exactly one member: every project the member belongs to is
reachable with it, and its notes and claims carry the member's login. A member may hold
several tokens, one for each machine or client, so one can be revoked alone.

| Command                             | Does                                                                                                                                                   |
| ----------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `sync-server token create LOGIN`    | Creates a token and prints it on standard output. `--name NAME` labels it, up to 100<!--=TOKEN_NAME_MAX_CHARS--> characters; `token` by default.       |
| `sync-server token list LOGIN`      | Lists the member's live tokens, newest first, as `id`, `name`, creation time, and last use, or `-`, with times in Unix milliseconds, never the secret. |
| `sync-server token revoke LOGIN ID` | Revokes the token whose `tok_` identifier `token list` shows. It stops working at once.                                                                |

`token create` shows the secret once, on standard output, so a script can capture it
while a note on standard error says where its identifier went. Sync keeps only the hash,
so a lost token is revoked and replaced, never recovered. A token never expires, and its
last use is recorded at most once a minute.

## Projects

<a id="sync-admin-projects"></a>

| Command                                                    | Does                                                                                                                                                                                                |
| ---------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `sync-server project create KEY --name NAME --owner LOGIN` | Creates a project owned by a member, with the onboarding milestone and tasks. `--repository OWNER/NAME` lists a repository, and repeats.                                                            |
| `sync-server project list`                                 | Lists every project, ordered by key, as key, name, owner, and repositories.                                                                                                                         |
| `sync-server project show KEY`                             | Prints the key, name, owner, repositories, whether agents decide, and each member with its role.                                                                                                    |
| `sync-server project repositories KEY`                     | Applies `--add` and `--remove`, each of which repeats, as the owner. Removals come first, and a repository an open task names is refused.                                                           |
| `sync-server project agents-decide KEY on`                 | Allows agents, as the owner, to [decide](@/docs/sync/human-input.md#sync-human-input-agent) questions of their tasks, as every project does at first; `off` makes every question wait for a person. |
| `sync-server project member add KEY LOGIN`                 | Adds a roster member to the project at once; no invitation waits for it.                                                                                                                            |
| `sync-server project member list KEY`                      | Lists the members, the owner first.                                                                                                                                                                 |
| `sync-server project member remove KEY LOGIN`              | Removes a member, which releases its claims and turns waits on it into `outside` waits. The owner cannot be removed.                                                                                |

The rules for keys, names, repositories, and the 20<!--=PROJECT_MEMBERS_MAX--> members a
project takes are in [Projects, Milestones, and Tasks](@/docs/sync/model.md).

### Projects Agents Create

<a id="sync-admin-agent-projects"></a>

By default, only `project create` creates projects. Start the server with
[`--agents-create-projects`](@/docs/sync/configuration.md#sync-config-serve) to also let
agents create them with the [`create_project`](@/docs/sync/mcp.md#sync-mcp-tools) tool.
The member whose token the agent holds owns the project. An agent creates one only while
that member owns fewer than 10<!--=AGENT_PROJECTS_OWNED_MAX--> projects and created
fewer than 3<!--=AGENT_PROJECTS_PER_DAY--> in the UTC day, those from `project create`
included. `project create` itself has no such limit. No command deletes a project, so
turn the flag on only when every member's agents may add projects.

## Ideas

<a id="sync-admin-ideas"></a>

These commands read and decide the ideas that the store holds. An idea is free-form text
from a member; a `proposed` one carries a plan, a milestone with its tasks, that waits
for the owner. A `submitted` or `planning` one has no plan, so it stays as it is and can
be neither accepted nor rejected. No command or tool adds one: to plan a goal, call
[`plan_goal`](@/docs/sync/mcp.md#sync-mcp-plan-goal).

| Command                              | Does                                                                                                            |
| ------------------------------------ | --------------------------------------------------------------------------------------------------------------- |
| `sync-server idea list PROJECT`      | Lists the latest ideas, the newest first, as identifier, state, submitter, and text.                            |
| `sync-server idea show PROJECT ID`   | Prints an idea, its failure reason if any, and its proposal: the milestone, the questions, and the task titles. |
| `sync-server idea accept PROJECT ID` | Accepts the proposal of a `proposed` idea and prints the idea, `M` and its milestone number, and the new tasks. |
| `sync-server idea reject PROJECT ID` | Rejects the proposal. `--reason TEXT` records one line.                                                         |

After its first line, `idea accept` prints a `related` line for each open task that may
conflict with a new task, with the reason and title, and an `unchecked` line for each
new task that some open tasks were compared with by title alone.

Accepting checks the proposal against the project as it is now, then creates the
milestone and all tasks in one step, with the rules of `create_milestone` and
`create_tasks`. The first rule it breaks refuses the whole accept.

## Standing Decisions

<a id="sync-admin-decisions"></a>

| Command                                       | Does                                                                                      |
| --------------------------------------------- | ----------------------------------------------------------------------------------------- |
| `sync-server decision list PROJECT`           | Lists the decisions ordered by topic, with who set each.                                  |
| `sync-server decision set PROJECT TOPIC TEXT` | Sets the decision of `merge`, `takeover`, or `dependency_bump`, replacing the one before. |
| `sync-server decision revoke PROJECT TOPIC`   | Revokes the decision, so a person is asked again.                                         |

The [human input page](@/docs/sync/human-input.md#sync-human-input-decisions) says what
a decision answers, and
[which questions only a person answers](@/docs/sync/human-input.md#sync-human-input-person-only).

## Rules

<a id="sync-admin-rules"></a>

A [rule](@/docs/sync/human-input.md#sync-human-input-rules) guides agents and answers
nothing by itself. To have Sync answer every question of a topic, set a
[standing decision](#sync-admin-decisions) instead.

| Command                                                       | Does                                                                                                                                                      |
| ------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `sync-server decision recorded PROJECT`                       | Lists the latest 50<!--=RECORDED_DECISIONS--> decisions of people and agents that still stand, as `seq`, basis, task, topic or `-`, question, and choice. |
| `sync-server decision rule list PROJECT`                      | Lists the live rules, the latest approved first, as `seq`, who approved it, question, and text.                                                           |
| `sync-server decision rule approve PROJECT QUESTION TEXT`     | Approves a rule with exactly this question and text, and prints it. `--source SEQ` names the decision it is made from.                                    |
| `sync-server decision rule replace PROJECT SEQ QUESTION TEXT` | Approves the rule in place of the live rule `SEQ`, which ends. `--source` works as above.                                                                 |
| `sync-server decision rule revoke PROJECT SEQ`                | Revokes the live rule `SEQ`, so agents read it no more.                                                                                                   |

When a standing decision can answer the topic of the source, `approve` and `replace`
print a second line that starts with `standing decision` and names the topic.

## Review Schedules

<a id="sync-admin-reviews"></a>

| Command                                  | Does                                                                                                                                                                     |
| ---------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `sync-server review list PROJECT`        | Lists the schedules ordered by lens: the lens, `on` or `off`, days between reviews, time box in hours, milestone, next due time, and scope.                              |
| `sync-server review set PROJECT LENS`    | Sets or edits the schedule of a lens. Each of `--enabled`, `--every-days`, `--milestone`, `--on-dependency-change`, `--scope`, and `--time-box-hours` changes one field. |
| `sync-server review remove PROJECT LENS` | Removes the schedule of a lens.                                                                                                                                          |
| `sync-server review preset PROJECT`      | Adds the preset schedule of each lens the project has none of, in the milestone `--milestone` names.                                                                     |

A lens with no schedule needs `--milestone` on its first `set`; the other fields start
from the lens's preset. The [review page](@/docs/sync/reviews.md#sync-reviews-change)
says what a change does.

## Add a Teammate

<a id="sync-admin-teammate"></a>

```bash
sync-server member add bob --sqlite sync.db
sync-server project member add acme bob --sqlite sync.db
sync-server token create bob --name laptop --sqlite sync.db
```

Give the printed token to Bob out of band, and tell him to use it as
[Connect an Agent](@/docs/sync/mcp.md#sync-mcp-connect) describes. To remove Bob later,
remove him from each project with `project member remove`, then from the roster with
`member remove`, which revokes his tokens too.
