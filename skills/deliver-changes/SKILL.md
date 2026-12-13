---
name: deliver-changes
description: Take a change in this checkout to a merged pull request when you, or a harness such as Claude Code or Codex, run checks, Git, pull request, or review steps outside an Agentty session; covers rechecks, rebases, pull request descriptions, stacks, local review, merging, and worktree and disk cleanup.
---

# Deliver Changes

Agentty sessions leave these steps to Agentty's own workflows and prompts. Follow them
whenever you, or a harness such as Claude Code or Codex, run checks, Git, pull request,
or review steps directly in a checkout.

- Never bypass `prek`-managed hooks with `--no-verify`, `--no-gpg-sign`, or an
  equivalent flag. Fix the failure.
- Run required checks once for the final relevant state. Reuse success only while
  source, tests, dependencies, toolchain, configuration, and relevant environment remain
  unchanged; rerun after invalidating edits, failures, or new evidence. Record each
  command, scope, and result at handoff.
- Leave a branch that is only behind `main` alone: the merge queue tests each pull
  request on top of `main`. Rebase it onto `origin/main` and push with
  `--force-with-lease` only when it conflicts with `main` or a check fails because of
  its base; never merge `main` into it.
- Fill `.github/pull_request_template.md` for PR descriptions. Its HTML comments are
  writing guidance: follow them, but never copy them into commit messages or PR
  descriptions.
- Branch each pull request from `main` unless the work splits into vertical slices, each
  fully usable on its own and depending on the one below it. Stack only those slices,
  and link them as a GitHub stack with the `gh stack` extension (`github/gh-stack`)
  instead of leaving separate pull requests with hand-set bases. Open each layer with
  its own filled template (`gh pr create --base <parent branch>`). Link in the same step
  that opens a layer, never at the end: once the second layer is open, run
  `gh stack link` with the pull request numbers from bottom to top, and append each
  later layer right after opening it with `gh stack link <stack number> <pull request>`.
  A pull request whose base is not `main` never stays open outside a stack, also while
  later layers are still being written. `link` records no local stack, so run
  `gh stack checkout <pull request>` before any other `gh stack` command. If the
  extension is missing, say so and ask for it; do not leave the stack unlinked silently.
- Merge a stack from the top so the whole stack enters the merge queue at once:
  `gh stack merge <top pull request> --yes`. A bare number resolves to a stack number
  before a pull request number, so check that it names the intended pull request. Stacks
  cannot bypass merge requirements, so the approval bypass in "Git and Releases" of the
  root `AGENTS.md` covers single pull requests only; an unapproved stack waits for a
  maintainer's approval.
- Review a branch locally before its pull request exists, never by opening a draft to
  review it there. Once its checks pass and its work is committed, run Agentty's focused
  review on `git diff <base branch>...HEAD`, such as `origin/main` or a stack layer's
  parent: follow `apps/agentty/src/app/template/review_assist_prompt.md` with the
  criteria `apps/agentty/src/app/review_rules.rs` selects for the changed paths and the
  conversation as session history, in a separate read-only agent when the harness offers
  one. Handle its suggestions as `crates/ag-session/src/template/apply_review_prompt.md`
  describes, and repeat for at most three rounds while actionable suggestions remain;
  only then open the pull request. An open pull request needs no further review unless
  its diff changed since the review, such as a fix for a failing check: then review that
  change before marking it ready or merging it. A rebase that leaves the diff unchanged
  needs no new review. When the task includes merging, merge a reviewed pull request as
  soon as every required check is green and the merge rules in "Git and Releases" of the
  root `AGENTS.md` allow it.
- Remove a worktree once the pull request for its branch has merged and nothing is
  working in it. Merged means `gh pr view <branch> --json state` reads `MERGED`: a pull
  request waiting in the merge queue is still open, and a squash merge leaves the branch
  out of `git branch --merged`. Before removing any worktree, check that its `HEAD`
  equals the pull request's `headRefOid` (`gh pr view <branch> --json headRefOid`), so a
  squash merge has landed everything; if it differs, leave the worktree and report it.
  Remove the ones this session created. When the task includes merging, wait for the
  queue to land the pull request first, and otherwise name the worktree at handoff as
  pending removal. Before handoff, check `git worktree list` for other merged leftovers
  and list them for the user; remove those only after the user confirms they are idle,
  because a clean, unlocked worktree can still belong to a running session. Leave
  Agentty session worktrees, on `wt/<id>` branches, to Agentty. Run
  `git worktree remove <path>` without `--force`: a refusal means uncommitted changes or
  a lock, so leave that worktree in place and report it. Once it is gone, delete the
  branch with `git branch -D <branch>`: the `headRefOid` check is what makes the forced
  delete safe after a squash merge.
- Disk is a budget: every worktree keeps its own build output, and its `target/` takes
  10 to 21 GB. Before starting a batch of subagents, run `df -h`; with less than about
  50 GB free, or less than 21 GB per worktree in the batch, remove merged worktrees and
  their `target/` before starting more. A subagent removes its worktree's `target/` once
  its work is pushed and no rebase or fix is expected, or when it stops with it pushed.
  Collection touches only the worktrees and build output this session created, plus
  leftovers the user confirmed idle above; never the user's own checkouts or another
  tool's worktrees.
