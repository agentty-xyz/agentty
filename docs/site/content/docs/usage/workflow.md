+++
title = "Workflow"
description = "Interface layout, session lifecycle, slash commands, and data location."
weight = 1
+++

<a id="usage-workflow-introduction"></a> Create a session, review its changes, then
merge locally or publish a review request. See
[Keybindings](@/docs/usage/keybindings.md) for shortcuts by view.

<!-- more -->

## Interface Layout

<a id="usage-interface-layout"></a> Use `Tab` and `Shift+Tab` to move between tabs.
Agentty restores the last tab on startup.

- **Projects**: Choose a repository; view activity, usage, and installed agent CLIs.
- **Sessions**: Create and manage work in merge-queue, active, and archive groups. Press
  `p` to switch projects. Each row shows a short model name, such as `opus-5.5`, and its
  reasoning level.
- **Settings**: Configure appearance, model defaults, and launch commands.
- **Platform**: Sign in to an Agentty Platform for the remote control and Sync it
  offers; see [Agentty Platform](@/docs/usage/platform.md) and
  [Agentty Remote](@/docs/usage/remote-control.md).

Press `?`, shown as `?: help` in the top bar, to list the shortcuts available on the
current page. With `NO_COLOR`, selections use bold reverse video.

Session chat shows `[size]`, the title, and added and removed line totals, plus any
linked review request. Scroll history with `j` / `k` or the arrow keys; `g` jumps to the
oldest output and `G` returns to the newest and follows updates. The composer border
shows `agent/model [reasoning]`, response style, speed when supported, and timers such
as `Timer: 2m 0s · Started 4m ago`. The footer shows the active directory, branch, and
ahead/behind counts.

Archiving a session while you type discards unsent drafts, partial answers, and attached
images. Up to eight session turns run at once; others wait for capacity.

### Projects and Discovery

Agentty opens the repository you launch it from. Otherwise, choose or add one in
**Projects**. Unavailable saved projects stay in your history and show an error when
opened. Older projects saved as repository subdirectories remain selectable with their
sessions and settings.

On first launch, a popup offers once to scan your home directory for repositories.
**No** is the default, and Agentty remembers your choice. Scanning may trigger
operating-system folder-access prompts.

In **Projects**, press `a` to add a repository root by path or `d` to discover
repositories in a folder. Paths can be absolute, relative to the current project, or
start with `~`. Scans search up to five levels and 200 repositories, skipping hidden
folders, Agentty worktrees, and directory symlinks. Select results with `Space`, then
press `Enter` to save them.

### Resource Usage

The list tab header shows `Processes`, `CPU`, and `RAM` (resident memory) for Agentty
and its descendant processes, including session agents, refreshed about every two
seconds. CPU can exceed `100%`, and shared memory may be counted more than once.
Detached processes are excluded.

### Project Sync

New worktrees start from the local base branch. Press `s` from a list tab to pull remote
changes first. Sync runs in the background; until it finishes, creating or starting
sessions, merging, and rebasing against that project's base checkout must be retried.
Other projects can sync at the same time. The top status bar shows the current project's
sync progress.

Sync and the background fetch reach only the remote you confirmed for the project; see
[Confirming the remote](@/docs/usage/forge-authentication.md#usage-forge-authentication-confirm-remote).

Ahead/behind counts come from a background fetch of the confirmed remote about every 30
seconds. When fetches keep failing, for example because the remote is unreachable or
rejects your credentials, Agentty retries less often, down to about every eight minutes,
and keeps showing counts from the last successful fetch. A successful fetch or `s` sync
restores the normal cadence.

A red `[merge conflict]` label means a session's committed branch conflicts with its
base.

For a linked GitHub pull request, a green `[ready]` label means GitHub reports the open,
non-draft request as cleanly mergeable under the repository's rules. `[ready (bypass)]`
appears when you can bypass branch protections, every required check has passed, and
either only a required approval is missing or a draft has no conflicts and no unresolved
review comments. Labels refresh every minute; a request that stays unchanged for a few
minutes is checked about every five minutes until it changes.

## Session Lifecycle

<a id="usage-session-lifecycle"></a>

| Status          | Meaning                                                  |
| --------------- | -------------------------------------------------------- |
| **Draft**       | Prompt staging or workspace setup; work has not started. |
| **InProgress**  | Agent is working.                                        |
| **Review**      | Changes are ready to inspect.                            |
| **AgentReview** | Focused review is running.                               |
| **Watching**    | Review-ready; linked review request is watched.          |
| **Question**    | Agent is waiting for clarification.                      |
| **Queued**      | Waiting in the Agentty or GitHub merge queue.            |
| **Rebasing**    | Session branch is syncing.                               |
| **Merging**     | Changes are merging into the base branch.                |
| **Merged**      | Merged remotely; waiting for manual local target sync.   |
| **Done**        | Completed; worktree removed.                             |
| **Canceled**    | Canceled; worktree removed.                              |

New sessions open the composer while their workspace is prepared; submit right away and
the prompt waits for setup. When the platform you are signed in to offers
[Sync](@/docs/usage/platform.md#usage-platform-sync) and the project names its
[Sync project](@/docs/usage/platform.md#usage-platform-sync-project), the first message
also waits for the platform's answer, which holds the session back while another session
works on the same task. If setup fails, press `s` in session view to retry. Prompts and
images whose turns never began survive restart; review the transcript before retrying a
turn interrupted during dispatch. Startup restores interrupted rebases to **Review**;
storage or Git cleanup failures must be resolved before startup finishes.

### Typical Transitions

```mermaid
flowchart TD
  Draft --> InProgress
  InProgress --> Question
  Question --> InProgress
  InProgress --> Review
  Review --> AgentReview
  AgentReview --> Review
  Review --> Watching
  Watching --> Review
  Watching --> InProgress
  Watching --> Rebasing
  Review --> Rebasing
  Rebasing --> Review
  Review --> Queued
  Queued --> Merging
  Queued --> Merged
  Merging --> Done
  Review --> Merged
  Merged -->|Manual target sync| Done
  Review --> Canceled
```

### Active Turns and the Message Queue

Press `Enter` during **InProgress** or **Rebasing** to queue a message. Messages,
session sync (`r`), and publishing (`p`) run in submission order after the active work
and are listed below the status. Repeated `r` presses queue one sync.

During **InProgress**, `Ctrl+C` removes the newest queued message; with none left, it
stops the turn and cancels queued branch actions. Rebases cannot be interrupted. Queued
chat survives project switching and an Agentty restart, planned or not. A restart that
interrupts the turn leaves the session in **Review** with its queued messages still
listed. They never start on their own, also not after a sync or a review request: your
next message or review-comment reply in that session runs them first, in order, and then
itself. Until then, `Ctrl+C` removes the newest of them while the session is in
**Review**, **Watching**, or **AgentReview**. If saving the queue fails, the session
shows a notice, because a restart could then lose a queued message or send one again.

Harnesses that accept input mid-turn, currently Claude and Codex, show `Ctrl+s` below
queued chat. It sends the queued messages into the running turn, oldest first, so the
agent reads them before it finishes; they then appear in the transcript as your prompts.
Messages with images still wait for the next turn, and any message the agent does not
accept stays queued with a notice. Stopping the turn discards them like the rest of the
queue. Other harnesses keep queued chat for the next turn, and so do task and graph
runs, which work in their own conversations.

While work runs, `/` offers only `/model`, `/reasoning`, `/style`, `/fast`, and
`/usage`. `/model` and `/fast` changes wait until the active work and queue finish and
appear as the last queued action; choosing the current value cancels the change. Pending
changes are lost on restart.

While composing, `Tab` focuses chat for scrolling; from there, `d` previews changes and
`q` returns to the list with the draft kept. Unsent drafts, with their cursor position,
also survive a restart or a crash: Agentty saves them about once a second while they
change and again when it exits, and reopening the session reopens its composer with the
draft. Pasted images are not kept with a saved draft: after a restart their placeholders
read `[image 1 not kept]` and so on. Sending, emptying, or canceling a draft removes it.

In Diff mode, add file, line, or range comments and press `s` to submit them with the
draft and images. Leaving Diff mode with unsent comments asks whether to submit them;
declined comments are kept until the next turn starts. Read-only sessions cannot submit
comments. See [Diff Mode](@/docs/usage/keybindings.md#diff-mode).

An open diff of a live worktree re-reads it every 10 seconds, so edits made while it is
open appear without reopening it. The selected file and line stay selected while they
still exist; an update waits while you edit a comment or select rows.

### Continuing Long Sessions

Follow-ups keep the active goal and accepted decisions unless you cancel or replace
them; a status question does not cancel work. Long sessions send opening and recent
context with access to the full saved history. Agents reuse successful checks while
their inputs are unchanged and still run repository-required checks.

### Focused Review

Agentty reviews a changed diff automatically when a session enters **Review**; unchanged
diffs and stopped turns are skipped. While an approved
[graph](@/docs/usage/graph-proposals.md) is running or waiting on you, the review waits
until the graph finishes, fails, runs out of provider calls, is canceled, pauses, or
only waits for a worktree or disk space. When a turn, such as an automatic orchestrator
turn, starts while the review prepares, the review waits until the turn ends. Press `f`
to show the review, request one, or bring a running review's progress into view. Results
stay visible until the next prompt. A conflict-free sync keeps them, and so does an
automatic orchestrator turn, which changes no files, whether the review finished before
the turn started or while it ran: the review shows again once the turn ends. A graph
node that changes the session's files ends it.

Reviews read the diff, conversation, files, and history and may browse, but recommend
checks instead of running them. Each finding is verified against source; findings whose
cited code does not match the diff are marked unanchored. Coverage lists processed and
unfinished files; a processed file is not guaranteed defect-free.

Each attempt has a 128-call budget and a 30-minute deadline. A `Partial` result keeps
its findings and lists unfinished checks; an empty suggestion list does not mean the
review completed. Press `f` and confirm regeneration to resume a partial review for
unchanged inputs, including after restart. Completed reviews, changed inputs, and
accepted syncs start fresh.

Reviews apply criteria for the changed file types and test code. They also flag added
code that duplicates existing code or could be materially simpler, but not naming or
formatting preferences. Add project criteria in `.agentty/review-rules.json` in the
session worktree:

```json
{
  "rules": [
    {
      "path_prefix": "src/api/",
      "extensions": ["rs"],
      "instructions": "Check authorization before accessing tenant data."
    }
  ]
}
```

Both filters must match when present; omit one to match everything. Use relative path
prefixes and extensions without dots; renames match old and new paths. Rules add to the
standard review policy, and an invalid file stops the review with an error. The file is
limited to 64 KiB and the selected criteria to 8,000 bytes; shorten instructions or
narrow the review if they exceed it. Regenerate a review to apply changed criteria.

Use `/apply` to have the agent verify suggestions and apply those that remain valid.
Agentty [automates this](@/docs/usage/workflow.md#slash-commands) for up to three
iterations.

### Session Output Markdown

Chat renders headings, lists, quotes, code blocks, and tables, keeping indentation when
lines wrap. Tabs use four-column stops.

<a id="usage-session-mermaid"></a> Mermaid code blocks render simple flowcharts (`TD`,
`TB`, and `LR`), entity-relationship diagrams, and sequence diagrams; labels over 32
characters are truncated. Unsupported or oversized diagrams stay readable as code.
Markdown file previews use the same renderer.

### Forking a Review Session

Press `F` in a **Review** or **AgentReview** session to fork it after confirmation. The
fork gets a new worktree from the source commit and a copy of the saved conversation;
uncommitted changes are not copied. Publishing, review state, usage, and timing start
fresh.

### Commit and Merge Behavior

After each file-changing turn, Agentty commits the changes. Until you publish the
branch, it creates or updates one session commit, and reverting all changes removes the
empty commit. After publishing, each file-changing turn adds a new commit instead, so
reviewers can see what changed since their last look.

The project's Fast model writes each message, honoring the coauthor setting; that can be
a [harness model](@/docs/agents/harness.md#backends-harness-fast-model). The session
commit message covers the cumulative changes, and a later commit covers only its turn.
If message generation fails, auto-commit stops and the worktree stays intact.

Agentty never commits a Git repository nested in the worktree, such as one an agent
created there; it stays on disk, untracked. Its diffs and status checks ignore
submodules. An initialized submodule still works as before. While any other repository
sits at a submodule path, Agentty stops committing and rebasing and says which path to
clear.

<a id="usage-title-refinement"></a> The Fast model also refines session titles from the
overall goal. Draft titles update as messages are staged, committed work uses the
session commit title, and failed refinement keeps the provisional title. Commits added
after publishing leave the title unchanged. Generated session titles, commit messages,
and review-request titles and descriptions are in English unless the project's agent
instructions specify another language. Harness models are the exception for session
titles: Agentty sends them the title request without the project's instruction files or
tools, so they refine titles in English.

A Git index lock is retried for five seconds, then reported as `[Commit Error]`. Agentty
never removes the lock; wait for active Git operations to finish, and let only the
repository owner remove a confirmed stale lock.

If the project has pre-commit configuration but no installed hook, session creation
warns you: continue with `Enter` or cancel with `Esc` / `q`, and install the hook with
`prek install` or `pre-commit install`. Commits without the hook show
`[Commit Warning]`; failing hooks stop commits.

Session commits and session sync run the pre-commit hook inside Agentty's native sandbox
for the session's worktree, with the grants of Harness session commands. Where the
sandbox cannot run, the hook runs without it and the session shows the sandbox warning.
The squash merge (`m`) and conflict resolution during project sync (`s`) run the hook in
a sandbox scoped to your checkout instead, and fail where the sandbox cannot run. Hook
tools keep their caches in the sandbox's temporary directory, so a session's first
commit and each squash merge set up hook environments again.

The hook sees a throwaway copy of the index and object directory, with the repository's
Git metadata read-only, so hook managers such as prek and pre-commit can set unstaged
changes aside and restore them; whatever the hook stages is discarded. A session commit
stages the worktree again after the hook passes, so files the hook rewrote are part of
it; the squash merge commits only what was staged before the hook ran. Hooks that write
references, such as `git stash`, still fail, and tools a hook starts must clear
`GIT_INDEX_FILE` and `GIT_OBJECT_DIRECTORY` before running Git in another repository.

Agentty's own Git commands run no other hooks, neither from the hooks directory nor
defined in Git configuration (`hook.<name>.command`): `commit-msg`,
`prepare-commit-msg`, and `post-commit` hooks are skipped, and pushes skip `pre-push`
hooks, so run `git lfs push <remote> <branch>` yourself if the project stores files with
Git LFS. Agentty's Git also ignores `remote.<name>.uploadpack` and
`remote.<name>.receivepack`, `fetch.all`, external diff and text-conversion programs,
and signature checks in logs. With Git 2.45.0 or later, or 2.39.4, 2.40.2, 2.41.1,
2.42.2, 2.43.4, 2.44.1 or a later patch release of those series, Agentty's Git never
fetches a missing object, so a partial clone (`git clone --filter`) cannot start
sessions until it has every object they need.

For an unlinked session, `m` queues a local squash merge using the session commit
message, followed by the titles of any commits added after publishing. The target
checkout must be clean. A failed rebase or merge returns the session to **Review**.
Linked review requests merge through their forge; see
[Review Request Sync](@/docs/usage/workflow.md#review-request-sync).

Session sync (`r`) rebases onto the local base for unpublished sessions, or onto the
fetched remote base for published ones. The session agent resolves conflicts; Agentty
stages the repairs, runs the installed pre-commit hook, and continues. After three
failed hook repairs, the rebase aborts with `[Sync Error]` and nothing is pushed. A
conflict clears the focused review. In the session list, `r` confirms and then syncs
every running or review-ready session of the active project; running sessions sync after
their turn, and each rejected sync reports `[Sync Error]` in its own session.

`[Main Checkout Warning]` means tracked files in the main checkout changed during a turn
and remain dirty. Inspect them before continuing.

### Continuing a Terminal Session

Press `c` on **Done** or **Canceled** to confirm a new continuation draft. It uses the
merged commit or saved conversation as context and leaves the original session
unchanged.

## Session Types

<a id="usage-session-types"></a> Press `a` on **Sessions** and choose a type.
Unavailable types are shown muted.

- **Regular**: The first `Enter` starts work.
- **Draft**: Each `Enter` stages a message; `s` starts them together and creates the
  worktree from the current base branch.

Any session can switch to Agentty's built-in agent loop by choosing `ag-harness` in
`/model`; see [Harness Agent](@/docs/agents/harness.md#backends-harness).

## Branch Publish Flow

<a id="usage-review-request-flow"></a> Press `p` to publish a GitHub pull request or
GitLab merge request. During a turn or rebase, publishing waits in the queue.

1. When the session's remote is not confirmed yet, Agentty asks you to confirm the
   remote it pushes to; see
   [Confirming the remote](@/docs/usage/forge-authentication.md#usage-forge-authentication-confirm-remote).
1. Keep the default branch name or enter one that does not exist remotely. The name is
   fixed after publishing. A new review request targets the session's base branch, so
   publishing stops before pushing when that branch is missing from the remote. An open
   review request that already exists for the branch keeps its own target.
1. Agentty pushes, then creates or refreshes an open review request. A first push under
   a name you entered expects that branch to be absent, and a later push expects it to
   hold exactly the commit the session last pushed. When the session has no record of
   the branch, as for the first push of the default name, or the branch moved since its
   last push, Agentty replaces it only when it holds a commit the session branch once
   had as its tip and has moved away from, the idea behind Git's `--force-if-includes`,
   and otherwise pushes only if that adds to what the branch holds; if not, it stops and
   names the commit the remote branch holds, so you can bring that work into the session
   branch or publish under another name. On a remote that pushes to another URL than it
   fetches from, or to several, such a branch is created or fast-forwarded, never
   replaced. A remote branch deleted after its pull request merged is created again by
   the session's next push.
1. The request URL appears in chat. Later completed turns push their new commits to the
   same branch automatically when no chat or sync is queued. Retry failed pushes with
   `p`.

A new review request takes its title from the session commit title, adjusted only to
satisfy repository PR/MR title rules. Titles then stay stable unless the primary
objective changes. Descriptions follow repository PR/MR instructions (`AGENTS.md`,
`CLAUDE.md`, or `GEMINI.md`), skills, and templates, or else use `Why?`, `What?`, and
`Impact?` sections. They compare the published branch with the request's current target
branch and exclude uncommitted edits. Updates preserve existing content, notes, and
checklists, and the coauthor setting adds one Agentty attribution footer. Generation
failures are reported for retry. Agentty checks for concurrent remote edits before
updating, but a later edit can still race.

<a id="usage-review-request-prerequisites"></a> Publishing requires Git credentials and
an authenticated forge CLI: `gh` for GitHub or `glab` for GitLab. See
[Forge Authentication](@/docs/usage/forge-authentication.md).

### Addressing Review Comments

Open linked comments with `c`, select actionable threads with `Space`, and press `Enter`
to have the agent address them in one turn. Resolved threads and standalone comments are
read-only; outdated unresolved threads stay actionable. While the session is busy, the
batch joins the queue; while clarification is pending, it waits for your answers. Only
one review-comment batch or watched follow-up can wait at a time.

After a successful commit and push, Agentty replies to each selected thread, in the
language of its latest reviewer comment, and resolves those reported as fixed. Threads
needing no change get an explanation and stay open; a reviewer follow-up makes them
actionable again. Review targets survive clarification and restart.

`[Review Comments Warning]` reports failures, and failed or incomplete batches stay
pending for the next turn. Later pushes retry saved replies while the fix commit is
still the branch tip, without duplicating posted replies; if the branch has changed,
continue the session to re-evaluate them. Stopping a review turn also stops its push and
thread updates, which remain retryable.

## Review Request Sync

<a id="usage-review-request-sync"></a> Published review-ready sessions refresh forge
status in the background:

| Indicator | Meaning                             |
| --------- | ----------------------------------- |
| `↑`       | Branch published; no request found. |
| `⊙ <id>`  | Request is open.                    |
| `✓ <id>`  | Request was merged.                 |
| `✗ <id>`  | Request was closed.                 |

A GitHub pull request waiting in its merge queue shows **Queued** until GitHub merges it
or removes it from the queue, which returns the session to **Review** or **Watching**. A
remote merge moves the session to read-only **Merged**, keeping its transcript and diff
in Active. Sync its local target branch with `s` from the list to move it to **Done**
and remove the worktree; if that fails, follow the warning and retry. Closing an
unmerged request cancels its session and removes its worktree.

### Merging a Pull Request

<a id="usage-review-request-merge"></a> While a GitHub pull request shows `[ready]` or
`[ready (bypass)]` and its session rests in **Review** or **Watching** with nothing
running or queued, press `m` in session view and confirm with `y`:

- **`[ready]`**: Agentty merges the pull request with the first method the repository
  allows: squash, then a merge commit, then rebase. If the base branch requires a merge
  queue, the pull request joins the queue instead and the session shows **Queued**.
- **`[ready (bypass)]`**: The confirmation asks `Bypass branch protections?`. Agentty
  marks a draft ready for review, then merges with your administrator rights, skipping
  the missing approval and any merge queue.

The session shows **Queued** while Agentty merges, so no reply, sync, or watched
follow-up starts meanwhile. Agentty reads the pull request again first and changes
nothing when it is not ready, is already merged or queued, or is not at the session
branch's commit; push or sync the session, then retry. `[Merge Error]` says why, and the
session returns to **Review** or **Watching**. A merged pull request moves the session
to **Merged**, as a remote merge does. A failure after a draft was marked ready leaves
it ready for review. GitLab merge requests are merged on GitLab.

### Watching a Review Request

<a id="usage-review-request-watch"></a> When you publish a branch that is not pushed
yet, Agentty asks whether to watch the review request, with `Yes` preselected: `Enter`
or `y` watches, `n` publishes without watching, and `Esc` cancels publishing. Press `W`
in session view to start or stop watching later.

A watched session shows **Watching** instead of **Review** and keeps every review
action. About once a minute, Agentty checks the request and starts at most one
follow-up. A request that stays unchanged for a few minutes, with no checks running, is
checked about every five minutes until it changes:

1. **Merge conflicts**: Syncs the branch as `r` does, unless the request now targets a
   different branch than the session.
1. **Review comments**: Addresses unresolved threads awaiting a response from you or a
   trusted author, as in
   [Addressing Review Comments](@/docs/usage/workflow.md#addressing-review-comments).
   Once all checks finish, failed checks join the same turn.
1. **Failing checks**: Once all checks finish, starts a turn to fix the failures. If
   other work is running, it waits in the queue as `fix N failing checks: <names>`. On
   GitLab, the head pipeline counts only when it ran on the request's latest commit or
   is a merged results or merge train pipeline, and a `canceling` pipeline has not
   finished yet.

Trusted authors are GitHub owners, members, and collaborators, GitLab project members
with at least the Developer role, and review bots listed in `.agentty/review-watch.json`
in the project folder:

```json
{ "trusted_bots": ["greptile-apps"] }
```

On GitHub, a listed login matches only a bot account; on GitLab, it matches the
username. A trusted bot's own failed check is not fixed separately, because its findings
arrive as comments. Without the file, no bot is trusted.

Each conflict or failed check is tried once per pushed commit, and each thread once per
new reviewer comment. If a fix turn pushes nothing, Agentty reruns the failed GitHub
Actions or GitLab pipeline jobs once; checks that still fail, or cannot be rerun, get
one `Leaving N failing checks to you` notice. `[Review Watch]` notices record each
follow-up and any failure, which is retried on the next check. Watching pauses during
turns, sync, and focused review, ends when you press `W` or the request is merged or
closed, and runs only while Agentty is open with the session's project active.

## Clarification Interaction Loop

<a id="usage-clarification-loop"></a> In **Question**, answer each question; Agentty
sends all answers together as one follow-up turn.

<a id="usage-question-options"></a> Choose an option with `j` / `k` or the arrow keys
and `Enter`, or move past the options to type a free-text answer; a blank answer means
`no answer`. Free-text answers support `@` file lookup and
[pasted images](@/docs/usage/workflow.md#usage-prompt-extras). Choosing a predefined
option discards images pasted for that question.

A Harness session asks **Run outside the sandbox?** when its agent needs a command to
leave the sandbox; only its predefined options allow the command. See
[running outside the sandbox](@/docs/agents/harness.md#backends-harness-outside-sandbox).

`Ctrl+C` from the answer input ends the turn without replying; for graph questions it
only closes the panel. `q` outside free-text input returns to the list, and reopening
resumes the unanswered questions. See
[Question Input](@/docs/usage/keybindings.md#question-input-free-text).

## Prompt Input Extras

<a id="usage-prompt-extras"></a> Paste a clipboard image with `Ctrl+V`, `Ctrl+Shift+V`,
or `Alt+V`; in a draft session, these also open the composer. Each image appears as
`[Image #n]`; typing that text does not attach a file. You can keep typing while
`Pasting image...` is shown, and `Enter` waits until the paste finishes. On Wayland,
image paste uses `wl-paste` when available; unsupported clipboards show an inline error.

`Up` / `Down` browse prompt history, keeping attached images. Type `@` to look up
repository files; Rust and Python files show their module documentation summary.
Unstarted drafts look up files in the project checkout. See
[Prompt Input](@/docs/usage/keybindings.md#prompt-input) for editing keys.

During a turn, the output shows a live timeline. Each message the model writes starts a
`•` step, with its time since the turn started on the right, and a dim `✻ Thought` line
for its reasoning. Below the steps, the turn's tool calls stay compact: one line of
totals, such as `52 tools · 1 failed · 1 running · 38 commands · 9 reads` followed by
MCP, skill, and other tool names with their counts, then only the call that finished
last and the calls still running. Each call row shows `✓`, `✗`, or a spinner, a verb
such as `Ran` or `Edit`, what the call acted on, and its result, such as `exit 0`,
`+38 −4`, or `rejected · <reason>`. A failed call keeps its last output lines, a running
call shows how long it has run, and a finished call that took 5 seconds or more shows
its duration. A status line above the composer leads with a word, such as `Deep-diving`,
that changes every 30 seconds of the turn. After it, a muted detail shows what the turn
does now and for how long, such as `Running a command 12s` or a reasoning title, then
the step count and the turn's time. The detail names only the kind of a running call,
because the call's row already shows what it acts on.

When a turn that called tools ends, a summary replaces the timeline above its saved
answer or error notice: `Edited` lists each changed file with its added and removed
lines and edit count, `Failed` lists failed calls with `✓` and how the turn recovered,
such as `→ rerun exit 0` or `→ retried after re-reading`, or `✗` when it did not,
`Explored` counts reads, searches, and commands, and `Used` counts MCP, skill, and other
tool calls. A `─ Worked` rule ends it with the turn's time, steps, tool calls, and
failures. A Codex patch that changes several files is listed under its first file with
the whole patch's line counts. Codex, Claude, Antigravity, and Harness report this
activity. Provider failures show a short error and captured output where available.

## Session Sizes

<a id="usage-session-size"></a> Sizes reflect lines changed against the base branch,
committed or not, and refresh while a turn edits files:

| Size    | Changed lines |
| ------- | ------------- |
| **XS**  | 0–10          |
| **S**   | 11–30         |
| **M**   | 31–80         |
| **L**   | 81–200        |
| **XL**  | 201–500       |
| **XXL** | 501+          |

## Slash Commands

<a id="usage-slash-commands"></a> Type `/` in the composer to open a fuzzy-matching
command picker. From session view, `/` opens a fresh composer, replacing any saved
draft.

| Command      | Action                                                       |
| ------------ | ------------------------------------------------------------ |
| `/apply`     | Verify and apply valid focused-review suggestions.           |
| `/graph`     | Request a [graph proposal](@/docs/usage/graph-proposals.md). |
| `/model`     | Choose a backend and model, including `ag-harness` models.   |
| `/reasoning` | Set reasoning effort for this session.                       |
| `/style`     | Choose concise, balanced, or detailed answers.               |
| `/fast`      | Toggle normal or fast responses for Claude or Codex.         |
| `/usage`     | Show this session's token usage and estimated cost.          |

`/apply` requires a completed focused review. Chat turns always run with editing
permissions; see [Permissions](@/docs/agents/backends.md#permissions).

See [Agents & Models](@/docs/agents/backends.md#selecting-a-backend) for speed costs and
model compatibility.

Agentty verifies and applies focused-review suggestions automatically, for up to three
turns per message; a new prompt resets that limit. A notice in the chat explains this
after a session's first message. Turn off `Auto Address Comments` in the project's
Settings to disable it.

`/style` applies to later turns: **Concise** keeps essential results, caveats, and
verification; **Balanced** adds useful context; **Detailed** explains decisions and
trade-offs. Explicit prompt instructions take precedence, and style never changes
permissions or required output.

### Session Usage

<a id="usage-session-usage"></a> `/usage`, or `u` in session view, opens the session's
token usage; `Esc` closes it, and `j` / `k` or `PgUp` / `PgDn` scroll it when it is
taller than the terminal. It reads only what Agentty recorded, plus each running turn's
usage after every completed model request, refreshes when new usage is saved, and never
calls a model. A failed or stopped turn keeps the usage its agent reported before it
ended, including a request cut off at its output limit. After a failed Claude Code turn,
the next turn counts only its main conversation at list price, leaving out subagents, so
the failed turn's usage is not counted twice.

The panel sums the estimated cost, tokens, turns, and requests, shows the latest and
largest context fill, and lists one row per model and purpose. Utility work such as
titles, commit messages, reviews, rebases, pull-request text, execution graph runs, and
graph chat appears dimmed after the model; anything else reads `other`, with a note
under the table. `Input` includes cached tokens and `Output` includes reasoning. Narrow
terminals drop the cache-write, reasoning, context, and cached columns first; the cost
column stays.

Figures carry a mark when they are not exact, and a note under the table names the
cause:

| Mark      | Meaning                                                                                            |
| --------- | -------------------------------------------------------------------------------------------------- |
| `≥`       | Lower bound: some requests reported no tokens or had no price, or the run predates detailed usage. |
| `≤`       | Upper bound: cached input priced at the input price, with no cache price.                          |
| `~`       | Both a lower and an upper bound.                                                                   |
| `≈`       | API-equivalent: plan-billed usage priced at API list prices; no per-token charge.                  |
| `?`       | Unreported: no request of that model reported token counts.                                        |
| `unknown` | Unpriced: no price for that model; a total over other priced models leaves it out.                 |
| `—`       | Not recorded: the backend does not report it, or the run predates detailed usage.                  |

A lower-bound cost below half a cent reads `≥$0.00`. Costs are estimates from built-in
list prices, configured prices, the agent's own report, or the cost a model endpoint
reports with each response; the provider's bill is authoritative. On a subscription
login, the panel title names the login, and costs are API equivalents: what the same
tokens would cost at the provider's API list prices. They are never added to charged
estimates; a total with both shows them side by side, such as `$1.20 + ≈$5.03`. A plan
model without an API twin reads `unknown`. See
[subscription logins](@/docs/agents/backends.md#backends-subscription-logins) for how
each backend is detected.

<a id="usage-session-usage-readout"></a> A live usage readout follows each turn. While a
turn runs, the right of its status line shows what fits in at most 40 columns of the
turn's input (cache included) and output tokens, the latest context fill, and the turn's
estimated cost, such as `ctx ▰▰▱▱▱ 38% · $0.24 turn` once a long prompt's tokens no
longer fit. A pane 80 columns wide or narrower leaves the status line no room for it.
Between turns the composer shows only the timer; open `/usage` for the session's context
and estimated cost. The readout updates after each completed model request, never per
streamed token. The gauge turns to the warning tone from 75% and the danger tone from
90%; without a known window the readout shows the prompt size, such as `ctx 71.2k`. It
uses the panel's marks, reads `$?` for a cost without a price and `local` for a local
model, and as space narrows drops the tokens, the gauge cells, and the turn cost in that
order.

### Session Trajectory

<a id="usage-session-trajectory"></a> `T` in session view opens the trajectory of an
`ag-harness` session: every settled turn as a collapsible tree beside an inspector. Each
turn shows its duration, tokens, and tool calls; expanding it lists, in order, the
prompt envelope (`CONTEXT`), your prompt (`USER`), reasoning (`THINKING`), assistant
text (`ASSISTANT`), each tool call with its target (`TOOL CALL`) and nested result
(`RESULT`), and the final answer (`ANSWER`). The inspector shows the selected node in
full: arguments, the whole tool output, and the turn's token usage. Token counts use the
usage panel's marks: `?` when no request in the turn reported usage, `≥` before a count
that some request left unreported, and `—` for a cached or reasoning count the provider
did not report. `/` filters the tree to nodes whose text matches. Terminals narrower
than 100 columns show one pane at a time; `Enter` on a leaf opens the inspector.

The page reads the session's durable harness history in the background, showing
`Reading the trajectory…` meanwhile, and never calls a model. It shows settled turns
only, so a running turn appears once it ends. The history keeps no tool durations or
exit statuses, so a result reads as answered or, when the turn stopped first,
`NO RESULT`; the session's system prompt is not part of it. Sessions on other agents
have no harness history, and the page says so.

## Settings Scope

Move the selection with `j` / `k`, then press `Enter` to open or edit a setting.

<a id="usage-settings-scope"></a> **Global settings** control the theme, the
[subagent limit](@/docs/agents/backends.md#subagent-limits), which applies after
restart, and two graph limits that apply at once. `Graph Writers` caps how many graph
nodes that change files run at the same time across all sessions: `Auto`, the default,
allows half your cores, at least two and at most eight, or choose `1`, `2`, `4`, or `8`;
it also sizes their [build job caps](@/docs/agents/backends.md#build-job-caps). Lowering
it lets running nodes finish and starts no new one until fewer run than the limit.
`Free Disk Floor`, 20 GiB by default, is the least free space a new
[standalone worktree](@/docs/usage/graph-proposals.md#worktree-space) needs; `0 GiB`
keeps no fixed amount, and
[Disk Floor](@/docs/core-components/execution-components/graph-resources.md#disk-floor)
has the rule. **Project settings** include model, reasoning, speed, and style defaults,
commit trailers, launch configurations, and automatic review addressing. Defaults affect
new sessions; use slash commands to change an existing one. `Share Host Caches` is not a
default: it applies from the next turn of every session in the project and has no slash
command. It lets sandboxed Harness sessions
[write your dependency caches](@/docs/agents/harness.md#backends-harness-host-caches),
which every build on your machine uses. See
[Backend Defaults](@/docs/agents/backends.md#selecting-a-backend) for the Smart, Fast,
and Review roles.

`Launch Configurations` is a command list: add with `a`, edit with `e` or `Enter`,
delete with `d`, and reorder with `J` / `K`. When Agentty runs in `tmux`, session-view
`o` runs a configured command in the worktree, or opens a selector if there are several.

## Data Location

<a id="usage-data-location"></a> Agentty keeps its database, logs, and worktrees in its
data root, normally `~/.agentty/`. Worktrees are removed when sessions finish, are
canceled, or are deleted; if quitting or a crash interrupts that cleanup, the next
startup removes what is left in the background. Set `AGENTTY_ROOT` to use another root;
each root allows one running Agentty instance. Agentty keeps the root's `db` directory
and the database files in it private to your user account. Session state, including
staged draft attachments, stays in the data root, so a project's `.agentty/` folder
holds only configuration you can commit.
