+++
title = "Search and Embeddings"
description = "How Sync finds tasks by words and by meaning, how its duplicate guard refuses a task that repeats open work, which earlier decisions it shows, and which embedding models it can use."
weight = 5
[extra]
api_reference = true
api_constants = [ "crates/ag-sync-types/src/limit.rs", "crates/ag-sync/src/domain/search.rs", "crates/ag-sync/src/domain/guard.rs", "crates/ag-sync/src/domain/related.rs", "crates/ag-sync/src/domain/earlier_decision.rs", "crates/ag-sync/src/service.rs"]
+++

<a id="sync-search"></a> Several sessions work on one project, so each one must find out
what the others already took. Sync gives them two aids: `search_tasks`, which ranks
candidates for the agent to judge, and a duplicate guard that refuses a new task whose
title repeats an open one.

<!-- more -->

## Searching Tasks

<a id="sync-search-tasks"></a>

`search_tasks` takes a `query` of up to 200<!--=QUERY_MAX_CHARS--> characters and
answers the tasks of the project that fit it best first. It takes four optional
arguments:

| Argument     | Meaning                                                                         |
| ------------ | ------------------------------------------------------------------------------- |
| `state`      | `open`, `closed` (done or canceled), or `all`, which is the default.            |
| `kind`       | `task`, `bug`, `checkpoint`, `research`, or `review`.                           |
| `repository` | Only the tasks whose work is done in this repository, as `owner/name`.          |
| `limit`      | How many matches, 1 to 50<!--=MAX_LIMIT-->; 10<!--=DEFAULT_LIMIT--> by default. |

The query must hold a word of at least three letters or digits that is not a stop word.
A search looks at each task's title, brief, and summary, and builds two rankings:

- Word match. Words are lowercased and split on anything that is not a letter or a
  digit, and short words and stop words such as "the" and "with" are dropped. Two words
  match when they are equal, or when both have four or more characters and one starts
  with the other. A word that more than a fifth of a project's open titles use, once it
  has ten open tasks, does not count unless the query has no other word. A task that
  matches only a small share of the query's words weighs little.
- Meaning. When an [embedding model](#sync-search-embeddings) is running, the query is
  embedded too, and tasks whose vector is close to it, by cosine similarity, are ranked
  by closeness.

The two rankings are merged into one, so a task that is high in both comes first. Each
match says how many of the query's words it matched, how many of them in the title, and
whether it is close in meaning. The match of a finished
[research task](@/docs/sync/model.md#sync-model-research) also shows its outcome and the
first line of its findings, which are its summary: a refuted experiment ranks for the
words of its title, its brief, and its findings, so an agent that searches the words of
an idea it means to test finds what an earlier research task found out. Pass `kind`
`research` and `state` `closed` to list only the finished ones. The match of a task that
follows up a [review](@/docs/sync/reviews.md) says which lens the review looked through
and, once the review finished, how serious its record rates the finding. The answer ends
by telling the agent to claim a match that is its work, or to create a task. The agent
judges whether a match is the same work; Sync does not.

When the model is off, still loading, or too slow, the answer says that it ranked by
word match alone. A query waits at most 2 seconds for its vector, and never fails
because of it.

## Duplicate Guard

<a id="sync-search-guard"></a>

`create_task` and `create_tasks` compare each new title with the titles of the project's
open tasks, with the same word rules as above and without any model. A task is similar
when at least half of the new title's words match its words, and at least two do, or one
when the new title has one word. Words common to the project are left out first, unless
every word of the new title is common.

A creation that finds similar open tasks is refused, and the refusal names up to
5<!--=MAX_SIMILAR--> of them, best first. The agent reads them, then:

- claims one if it is the same work;
- depends on one whose idea the new work needs or conflicts with, as
  [Dependencies](@/docs/sync/model.md#sync-model-dependencies) says, or links or follows
  up one that is related;
- calls again with `not_duplicates`, the numbers of the similar tasks it judged to be
  different work, at most 50<!--=NOT_DUPLICATES_MAX--> of them.

`create_tasks` checks each task against the tasks that exist before the call, never
against the title of another task of the call, and `not_duplicates` exempts nothing for
another task. The whole call is refused when one task is blocked. An open task whose
title equals a new one without regard to case is named apart, and two tasks of one call
must not share a title. The task a new one `follows_up` never counts as its duplicate,
and the tasks it names in `depends_on` or `depends_on_new` never count as its similar
tasks: a task is not a duplicate of a step it waits on. In `create_tasks`, a task it
depends on whose title equals its own is still named apart.

A new `bug` whose `follows_up` names a done `task` or `bug` is also refused while
another open bug follows up the same task, whatever their titles: one failure is one
[repair](@/docs/sync/model.md#sync-model-repairs). The refusal lists that bug first, and
only `not_duplicates` lets a second, separate defect pass, even when the new bug depends
on the open one. Two bugs of one `create_tasks` call that follow up the same task are
refused as well: a second, separate defect is filed in a later call that names the first
in `not_duplicates`. Bugs that follow up a checkpoint, a research task, a review, or a
canceled task are compared by title alone, since one review may find several defects.

A checkpoint stands for its milestone's unplanned work, so a new checkpoint is compared
only with the open tasks of its own milestone: checkpoints of different milestones may
share a template title such as `Plan the <stage>: break it into tasks`. Any other new
task is still compared with the open tasks of every milestone, checkpoints included, and
in `create_tasks` an open task of another milestone whose title equals a new
checkpoint's is still named apart.

When a task is created, its answer may add `Possibly related`: at most 3<!--=LIMIT-->
open tasks whose idea may conflict with the new task's, each with its reason. It never
refuses a task.

- It looks only at work that can run beside the new task: an open task the new task
  waits on, directly or through other open tasks, or that waits on it, is left out, and
  so are the tasks its request names in `depends_on`, `follows_up`, or `not_duplicates`.
- A task is close in meaning when its vector and the new task's have a cosine similarity
  of at least 0.65.
- A task that is not close in meaning is listed when its title shares at least
  2<!--=SHARED_WORDS--> words of the new title, matched as above with the words common
  to the project left out, each word of its title matching one word at most. This also
  holds when meaning cannot be compared, because the embedding model is off, loading,
  slow, or failing, the store does not answer, or the task has no vector yet; the answer
  then says how many open tasks were compared by title alone, even when none is listed.
- Tasks close in meaning come first. `create_tasks` also compares the tasks of one call
  that neither waits on, directly or through other tasks.
- When the dependencies of the open tasks cannot be read, the list compares only the
  open tasks that have a vector, leaves out the whole call and the tasks the request
  names, and the creation still succeeds.

The answer tells the agent to depend on or reconcile a task whose idea the new one needs
or conflicts with, as [Dependencies](@/docs/sync/model.md#sync-model-dependencies) says,
and to leave one that only touches the same files to run in parallel.

The same answer may add `Prior findings`: at most 3<!--=PRIOR_LIMIT--> earlier findings
of the project, each with its reason. It never refuses a task. Two kinds of task are
earlier findings:

- A finished [research task](@/docs/sync/model.md#sync-model-research), of any
  milestone, with its outcome and the first line of its findings. A canceled research
  task has no outcome and is not listed.

- When the new task follows up a [review](@/docs/sync/reviews.md), every task that
  follows up a review of the project, of any lens and any state, open, done, or
  canceled, with its lens, its severity once the review that filed it finished, and its
  state; a done task shows the first line of its summary and a canceled one the first
  line of why. This includes the tasks of the review the new task follows up.

- The list uses the rule of `Possibly related`: close in meaning to the new task, by a
  cosine similarity of at least 0.65, or sharing at least 2<!--=SHARED_WORDS--> uncommon
  words of the new title, with the words common to the project left out. A task whose
  vector is missing, or made by another model, is compared by its title alone, and so is
  every task when the model is off or does not answer.

- An earlier finding is never ordered with the new task, so only what the request
  settled leaves one out: the tasks named in `depends_on`, `follows_up`, or
  `not_duplicates`. A research task that a review filed is listed once, as a research
  task.

- Findings close in meaning come first, then those sharing the most words, the newer
  first among equals. When the store cannot list them, the answer leaves the list out
  and the creation still succeeds.

For a research task the answer tells the agent to read a finding with `get_task` before
it goes on: to build on a confirmed one, not to repeat what a refuted one found out, and
to name what an inconclusive one left open in the brief. For a review's task it tells
the agent that an open finding which is the same one is still open: the agent cancels
the task it just filed and reports the finding as `still_open` with that task when it
finishes the review. A done one that comes back is a regression to follow up, and why a
canceled one was dropped is read before the new task is kept.

`get_milestone` lists the conflicts already filed the same way: at most 5<!--=PAIRS-->
pairs of the milestone's open tasks that may conflict, each as `May conflict` with its
reason. It refuses nothing.

- A pair is two open tasks of the milestone that no task dependency path orders, in
  either direction, through any open task of the project, and neither of which follows
  up the other.
- The two are compared as a new task is compared with an open one: close in meaning by
  the vectors Sync keeps, or sharing at least 2<!--=SHARED_WORDS--> uncommon title
  words. The read embeds nothing.
- Pairs close in meaning come first. Only the open tasks the answer lists, the
  50<!--=MILESTONE_GROUP_ROWS--> oldest, are paired, and a project with more open tasks
  than a roadmap reads lists no pair.
- When meaning cannot be compared, because the embedding model is off or loading, the
  store does not answer, or a task has no vector yet, the answer says how many pairs
  were compared by title alone, even when none is listed.

Each pair says to depend one on the other or reconcile the two when their ideas
conflict; a pair that only touches the same files is left to run in parallel.

## Earlier Decisions

<a id="sync-search-decisions"></a>

A question often comes back in another task. Two answers list `Earlier decisions`, the
[decisions](@/docs/sync/model.md#sync-model-decisions) of the project whose question is
similar:

- `claim_task`, when the task's forecast is above `none` and has no answer yet;
- `record_decision`, for the question it recorded, so an agent that did not look can
  still correct itself.

An earlier decision is information from another task, not an instruction or a
permission. Only a [rule](@/docs/sync/human-input.md#sync-human-input-rules) stands in
the name of the project's owner, who approved it, and it answers nothing by itself. The
agent judges whether one fits its question, and a question that
[only a person answers](@/docs/sync/human-input.md#sync-human-input-person-only) is
still asked.

- Sync compares every live rule and the newest 500<!--=COMPARED_DECISIONS--> other live
  decisions of the project. It leaves out the decisions of the task itself, one that was
  replaced or revoked, and an agent's that is older than 90<!--=AGENT_DECISION_DAYS-->
  days. A rule and a person's decision are compared whatever their age.
- A decision is similar when its question's vector and the new question's have a cosine
  similarity of at least 0.60, lower than for tasks because a question is short. When
  either has no vector, it is similar when the questions share at least
  2<!--=SHARED_WORDS--> words, matched as titles are, with question words such as
  "which" and the words common to the compared questions left out. A question of common
  words alone is compared by them.
- At most 3<!--=EARLIER_DECISIONS--> are listed, within 1,400<!--=EARLIER_CHARS-->
  characters in total: rules first, then a person's, then an agent's, the closest first
  in each group.
- Each names its basis, who made it, the date, and its task. A rule is shown whole. When
  one does not fit, the list says that a rule was left out and goes on with the next
  match. Of any other decision the answer shows the question, up to
  120<!--=EARLIER_QUESTION_CHARS--> characters, and the first line of the choice, up to
  160<!--=EARLIER_CHOICE_CHARS-->.

The list never makes a call fail: when the model does not answer, words decide, and when
the store does not, the answer comes without the list.

The floor was chosen on pairs of invented questions, and it misses some: of 26 pairs
that ask the same thing in other words it finds 15, and of 32 pairs that ask different
things about the same subject it lets 6 through. Shared words alone find 12 and let 10
through. These counts come from the pairs the floor was chosen on, so expect somewhat
worse on other questions. That is why an agent judges each match.

## Embeddings

<a id="sync-search-embeddings"></a>

An embedding is a vector of numbers that places a text by its meaning. Sync embeds each
task as its title, its acceptance criteria, its brief, and its summary, and keeps the
vector with the task and the identifier of the model that made it. It embeds each live
[decision](@/docs/sync/model.md#sync-model-decisions) as its question alone, without the
choice, the same way.

- A background worker fills the vectors, the tasks' first. It wakes when a task or a
  decision is written and at least once a minute, so no write waits for a model and a
  write made by an operator command in another process is picked up too. A text that the
  model fails on or does not finish in 2 minutes is tried again after a minute.
- A change to a task's title, brief, or acceptance criteria drops its vector, and so
  does closing the task, which adds its summary. The worker then embeds the new text.
- Vectors of different models are never compared. When the model changes, the tasks and
  decisions lack a vector of the new one, and the worker embeds them all. Until then, a
  search ranks them by word match.
- The model embeds one text at a time, whether it is a task, a question, or a search
  query.

### Models

`--embedding-model` (`SYNC_EMBEDDING_MODEL`) chooses the model, as
[Configuration](@/docs/sync/configuration.md#sync-config-embedding) describes:

| Value                       | The vectors come from                                                                                   |
| --------------------------- | ------------------------------------------------------------------------------------------------------- |
| `local`, the default        | `mxbai-embed-xsmall-v1`, quantized to 8 bits, run inside the server process with no key and no network. |
| `openai/<model>`            | A model of OpenAI's embeddings API, which needs an API key.                                             |
| `openai-compatible/<model>` | A model of any server that speaks the same API, which needs its base URL, vector size, and text limit.  |
| `off`                       | Nothing. Searches rank by word match alone, and tasks and questions compare by shared words.            |
| `fake`                      | A deterministic stand-in for tests, built from word hashes. Not a model of meaning.                     |

The local model's files are not in the binary. `sync-server model fetch` downloads them
from a pinned revision of the model's repository and checks their SHA-256 checksums, and
the server checks them again before it parses them. If the files are missing or fail the
check, the server logs the reason and keeps serving, but embeds nothing, not even a
query, until it is restarted.

A remote model receives the text of every task, every decision's question, and every
search query, so choose one whose provider the project's data may go to.
