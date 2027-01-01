---
name: manage-worktrees
description: Create, build in, and collect the worktrees of agents that a harness such as Claude Code or Codex runs; covers location, names, build output, disk budget, and removal. Use before creating a worktree, starting agents in parallel, or freeing disk.
---

# Manage Worktrees

The deprecated Agentty app stays installed on some machines. It manages worktrees of its
own, in `~/.agentty/wt` unless configured otherwise, on branches under `wt/`: this skill
leaves them alone, and an agent that app runs skips this skill.

## Place and Name

- Every worktree you make for an agent lives directly in `.claude/worktrees/` of the
  main checkout of the repository it belongs to; the main checkout is the first entry of
  `git worktree list`. A worktree of another repository goes under that repository's own
  main checkout. Never put one beside a checkout, in a temporary directory, or in the
  Agentty app's worktree directory. A worktree that a harness places elsewhere is that
  harness's to manage.
- Nothing but worktrees lives in `.claude/worktrees/`: no shared build directory, cache,
  note, or scratch file.
- One worktree serves one task or pull request and one agent at a time, on a branch of
  its own, never on a detached `HEAD`. The main checkout is the user's: never switch its
  branch, and do a task's work in it only when the user works there with you.
- Name the directory and the branch alike: lowercase words joined by hyphens that name
  the change, without `/`. A research task is the exception: its branch is
  `research/<slug>` and its directory `research-<slug>`. A worktree the harness makes
  for an agent keeps the harness's names. Never begin a branch name with `wt/`: those
  branches are the Agentty app's.

## Create

- Create a worktree from fresh `origin/main`:
  `git -C <main checkout> fetch origin main`, then
  `git -C <main checkout> worktree add --no-track -b <name> <main checkout>/.claude/worktrees/<name> origin/main`.
  `--no-track` keeps `main` from becoming the branch's upstream, so the first push is
  `git push -u origin <name>`. A layer of a stack starts from its parent branch instead.
  In a worktree the harness made, run `git fetch origin main` and
  `git merge --ff-only origin/main` before the first edit.
- Name every other checkout by absolute path: a relative path resolves from the
  worktree, not from the main checkout.

## Build

- Each worktree builds into its own `target/`, in the inherited environment. Never use
  `CARGO_TARGET_DIR` or `--target-dir` to share a build directory between worktrees or
  to put it outside the worktree: Cargo can then reuse one worktree's artifacts for
  another's sources, so tests pass or fail on code the branch does not hold. Where the
  repository configures a compiler cache, that cache is what worktrees share.
- The session gives each building agent its `CARGO_BUILD_JOBS` and
  `NEXTEST_TEST_THREADS`, both the core count divided by the number of agents building
  at once, and at least 2. Without the second, each agent's tests run one per core.

## Disk

- Budget 20 GB of build output for each worktree and keep 50 GB free. Before starting
  worktrees, read `df -h` for the checkout's volume: starting N needs 50 GB plus N times
  20 GB free, and N counts the worktrees already started that have not built yet. With
  less, collect first, then start fewer.
- An agent reads `df -h` before its first build and before a coverage run. With less
  than 20 GB free it starts no build and reports the shortage; it never skips a required
  check to save disk.
- An agent removes its worktree's `target/`, and any other ignored build output it made,
  when its work comes to rest: its pull request is open with every required check green,
  its commits are on `origin/main`, or it stops for any other reason. A push alone is
  not rest: a fix commit builds again.

## Land and Stop

- Before it stops, an agent commits its work and pushes its branch, following the
  repository's own rules for commits and pull requests, and reports the worktree's path
  and branch. When a hook refuses the commit, it reports the path and the refusal; it
  never bypasses the hook.
- An agent finishing a research task pushes the `research/<slug>` branch first
  (`git push -u origin research/<slug>`), whatever the finding: the remote branch is
  where a research task's throwaway code is kept.
- Work has landed when the worktree is clean (`git status --porcelain` prints nothing)
  and, after `git fetch origin main`, one of two tests holds. Either the branch holds a
  commit of its own, every commit of `HEAD` is on `origin/main`
  (`git rev-list --count HEAD --not origin/main` prints `0`), and so are the changes of
  its last work; or a pull request of the branch is `MERGED` and its `headRefOid` equals
  `HEAD` (`gh pr list --head <branch> --state all --json state,headRefOid`; an empty
  list means it has none), which is how a squash merge shows. A pull request in a merge
  queue is still open.
- A branch holds a commit of its own when its reflog
  (`git reflog show --format='%H %gs' <branch>`) has an entry whose subject (`%gs`)
  starts with `commit`, `cherry-pick`, `revert`, or `am`, or is a `merge` or `pull` that
  does not end in `Fast-forward`. Its last work is the newest entry, of that reflog or
  of `HEAD`'s when detached, whose subject does not start with `reset:`, `checkout:`, or
  `branch:`; its changes are on `origin/main` when `git cherry origin/main <hash>`
  prints no `+` line. The same must hold for the commit each such move left, the entry
  below it: work reset away keeps the worktree. A clean worktree with nothing ahead of
  `origin/main` and its last work on it holds no work when its branch holds no commit of
  its own or its `HEAD` is detached: it goes when its agent has finished, or when
  nothing in it changed for a day.
- A clean worktree on a `research/<slug>` branch whose `HEAD`, last work, and the
  commits it moved away from are on `origin/research/<slug>` has landed as well:
  collection removes it with its local branch and never the remote branch. An unpushed
  research task stays.
- A landed worktree goes together with its local branch. Everything else stays until it
  lands or the user says to discard it: uncommitted or untracked files, commits that are
  not on `origin/main`, and a pull request that is open, closed unmerged, or merged from
  a different head.

## Collect

- The session collects, not the subagent: after a subagent reports that its work landed,
  before each batch, and whenever free disk is below the budget. Where the root
  `AGENTS.md` names a worktree collector, the session runs it after
  `git fetch origin main`, from a checkout of the repository whose worktrees it
  collects, never from a worktree it would collect, and its dry run first when unsure;
  otherwise the session applies these rules by hand.
- Collection removes each landed worktree with its branch, and each worktree without
  work once nothing in it changed for a day. It keeps and reports one that holds ignored
  files other than build output (`git status --porcelain --ignored`):
  `git worktree remove` deletes them silently. It leaves whole a worktree that a running
  process uses (`lsof -d cwd`, `ps`) or that a lock of another running session holds,
  and, unless its pull request merged, one that changed within the last hour. It reports
  every worktree it kept, with the reason, and every other entry of
  `.claude/worktrees/`, which it leaves in place.
- The build output of an unlanded worktree is a cache that only its own agent removes,
  with one exception: while free disk is below the budget, collection also removes the
  `target/` of each unlanded worktree that it does not have to leave whole. The next
  build restores it.
- By hand, run `git worktree remove <path>` without `--force`, then
  `git branch -D <branch>`; the landed test is what makes that delete safe. A refusal
  means uncommitted or untracked files or a lock: leave the worktree and report it.
- A harness locks the worktrees of its agents. Release a lock with
  `git worktree unlock <path>` only when the process it names has exited, or when it
  names this session's own harness and the worktree's agent has finished.
- Never run `git worktree prune`, `git worktree remove --force`, or `rm -rf` on a
  worktree: the first also deletes the record of a worktree that another tool is
  creating, and the others delete work. For a worktree whose directory is gone,
  `git worktree remove <path>` drops its record, after `git worktree unlock <path>` when
  it is locked.

## Never Touch

These rules bind collection and everything that is not your own task's work:

- Never delete from, clean, or switch the main checkout or any other checkout the user
  made outside `.claude/worktrees/`, and never delete its branches or its `target/`.
- Never create, change, or remove the Agentty app's worktrees: the branches under `wt/`
  and the directories in the app's own worktree directory.
- Never touch a worktree outside the main checkout's `.claude/worktrees/`, or
  uncommitted, untracked, or unlanded work, with the worktree, branch, and lock that
  hold it, whichever session made it.
