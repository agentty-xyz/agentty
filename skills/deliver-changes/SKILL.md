---
name: deliver-changes
description: Take a change in this checkout to a merged pull request when you, or a harness such as Claude Code or Codex, run checks, Git, pull request, or review steps outside an Agentty session; covers rechecks, rebases, pull request descriptions, stacks, local review, and merging.
---

# Deliver Changes

Agentty sessions leave these steps to Agentty's own workflows and prompts. Follow them
whenever you, or a harness such as Claude Code or Codex, run checks, Git, pull request,
or review steps directly in a checkout.

## Checks

- Never bypass `prek`-managed hooks with `--no-verify`, `--no-gpg-sign`, or an
  equivalent flag. Fix the failure.
- Run required checks once for the final relevant state, as
  `skills/validate-changes/SKILL.md` describes. Reuse success only while source, tests,
  dependencies, toolchain, configuration, and relevant environment remain unchanged;
  rerun after invalidating edits, failures, or new evidence.
- Rerun a check that failed on infrastructure (no runner, a network, TLS, or DNS error,
  a registry timeout) without asking: the failed jobs alone
  (`gh run rerun <run id> --failed`), waiting longer before each attempt, at most five
  times; then report it. A failing test, lint, or build is not such a failure.

## Branches

- Branch each pull request from `main`, unless it needs an unmerged branch: then start
  it from that branch's pushed tip, as a stack layer.
- Leave a branch that is only behind `main` alone: the merge queue tests each pull
  request on top of `main`. Rebase it onto `origin/main` and push with
  `--force-with-lease` only when it conflicts with `main` or a check fails because of
  its base; never merge `main` into it.

## Stacks

- Work that depends on an open pull request goes up as a layer of a GitHub stack: a
  vertical slice, fully usable on its own, on top of the one it needs. Link the layers
  with the `gh stack` extension (`github/gh-stack`); if it is missing, say so and ask
  for it.
- Open each layer with its own filled template (`gh pr create --base <parent branch>`)
  and link it in the same step: `gh stack link` with the pull request numbers from
  bottom to top once the second layer is open, then
  `gh stack link <stack number> <pull request>` for each later layer. A pull request
  whose base is not `main` never stays open outside a stack.
- `link` records no local stack, so run `gh stack checkout <pull request>` before any
  other `gh stack` command.
- When a parent merges before its layer, run `git fetch origin` and
  `git rebase --onto origin/main <parent commit the layer was built on>`: a plain rebase
  replays the parent's commits, which the squash merge replaced.
- A dependent branch lands only after every parent, and its documents and instruction
  texts state only what is true on `main` once it lands.

## Review

- Review a branch locally before its pull request exists, never by opening a draft to
  review it there. Once its checks pass and its work is committed, run Agentty's focused
  review on `git diff <base branch>...HEAD`, such as `origin/main` or a stack layer's
  parent: follow `apps/agentty/src/app/template/review_assist_prompt.md` with the
  criteria `apps/agentty/src/app/review_rules.rs` selects for the changed paths and the
  conversation as session history.
- Run the review in a separate read-only agent when the harness offers one; otherwise
  review the diff yourself against the same criteria and say so at handoff.
- Handle its suggestions as `crates/ag-session/src/template/apply_review_prompt.md`
  describes, and repeat for at most three rounds while actionable suggestions remain;
  only then open the pull request.
- An open pull request needs another review only when its diff changed since the last
  one, such as a fix for a failing check: then review that change before marking it
  ready or merging it. A rebase that leaves the diff unchanged needs none.

## Pull Request

- Keep a pull request to one concern. Title it with a plain imperative sentence that
  names the outcome, without a Conventional Commit prefix such as `feat:`.
- The squash merge writes the pull request's title and description as the commit on
  `main`, so a branch commit needs only a subject.
- Fill `.github/pull_request_template.md` for the description. Its HTML comments are
  writing guidance to follow, never text to copy.
- Open the pull request as a draft (`gh pr create --draft`) and mark it ready
  (`gh pr ready <pull request>`) once every check is green on its head commit.

## Merge

- The merge requirements are in "Git and Releases" of the root `AGENTS.md`. When the
  task includes merging, merge a reviewed pull request as soon as they are met.
- A pull request has merged only when `gh pr view <pull request> --json state` reads
  `MERGED`: one waiting in the merge queue is still open. When the queue removes it,
  because it conflicts with `main` or a check failed there, rebase or fix it, wait for
  its checks, and merge again.
- Wait on a pull request with one watcher, such as
  `gh pr checks <pull request> --watch`, never several at once.
- Merge a stack from the top so the whole stack enters the merge queue at once:
  `gh stack merge <top pull request> --yes`. A bare number resolves to a stack number
  before a pull request number, so check that it names the intended pull request.
- After a merge, bring the local `main` up to date: `git pull --ff-only` in the checkout
  that has `main` checked out, or `git fetch origin main:main` when none has. Never
  discard local changes to do it; report a `main` that cannot fast-forward.

## Worktrees

- Create, build in, and remove worktrees as `skills/manage-worktrees/SKILL.md` says.
  When the task includes merging, wait for the merge queue to land the pull request
  before its worktree is collected; otherwise name the worktree at handoff as pending
  removal.
