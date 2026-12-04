+++
title = "Forge Authentication"
description = "GitHub and GitLab CLI setup for branch publishing and review-request publishing."
weight = 3
+++

<a id="usage-forge-authentication"></a> Agentty uses plain Git for branch publishing and
then uses the forge CLI for pull-request or merge-request actions.

`p` pushes the branch before creating a review request. Authenticate both Git and the
forge CLI: HTTPS remotes need Git credentials; SSH remotes need an SSH key.

For the session-view publish flow, see [Workflow](@/docs/usage/workflow.md).

<!-- more -->

## GitHub

<a id="usage-forge-authentication-github"></a> Use this setup when the repository remote
is on GitHub.

1. Run `gh auth login`.
1. Choose the target host such as `github.com`.
1. Pick the Git protocol Agentty should use for branch publishing: `https` or `ssh`.
1. If you picked `https`, run `gh auth setup-git` after login so Git can use `gh` as a
   credential helper for branch pushes.
1. Verify the setup with `gh auth status`.

Review watch's automatic check rerun needs a token with Actions write access. Without
it, review watch still sees failing checks and reports that it could not rerun them.

[Merging a pull request](@/docs/usage/workflow.md#usage-review-request-merge) with `m`
runs `gh pr merge`, so the account needs permission to merge into the base branch; a
bypass merge also needs the right to bypass its branch protections.

<a id="usage-forge-authentication-gh-stack"></a> Linking the pull requests of nodes
built on one another into a
[GitHub stack](@/docs/usage/workflow.md#usage-node-pull-request-stacks) needs the
optional `gh-stack` extension: `gh extension install github/gh-stack`. Without it, they
keep the bases Agentty set by hand.

## GitLab

<a id="usage-forge-authentication-gitlab"></a> Use this setup when the repository remote
is on GitLab.

1. Run `glab auth login`.
1. Choose the target host such as `gitlab.com` or your self-hosted hostname.
1. Pick the Git protocol Agentty should use for branch publishing: `https` or `ssh`.
1. Verify the CLI login with `glab auth status --hostname <hostname>`.
1. If you picked `https`, also configure Git itself for HTTPS pushes: either a
   credential helper or a personal access token that Git can use when `git push` prompts
   for credentials.

If `glab auth status` says you are authenticated but Agentty still reports a
push-authentication failure, the missing piece is Git HTTPS credentials rather than
`glab` authentication.

## Repository Settings Agentty Ignores

<a id="usage-forge-authentication-repository-settings"></a> Agentty pushes and reads the
remote without the repository's own Git configuration: only your global and system
configuration apply. A credential helper, `core.askPass` program, proxy, or
`core.sshCommand` set in the repository's `.git/config` does not apply to Agentty's
pushes. Agents can write that file, and Agentty pushes outside their sandbox, so such a
setting would let an agent run a program as you.

Two settings still give one repository its own credentials:

- An HTTPS credential helper scoped to the repository's URL, in your global
  configuration:
  `git config --global credential.https://github.com/owner/repo.git.helper <helper>`.

- An SSH key for one repository, through a host alias in `~/.ssh/config`, used as the
  remote's address:

  ```text
  Host github-work
    HostName github.com
    IdentityFile ~/.ssh/id_work
  ```

  with the remote set to `git@github-work:owner/repo.git`.

Other repository-level settings, such as `http.extraHeader`, `http.sslCAInfo`, and
global settings keyed on the repository's folder (`includeIf "gitdir:..."` or
`onbranch:`), do not apply either; set them globally for the remote's address instead.

A token written into the remote's URL keeps working, and Agentty removes it from the
messages it writes, but Git itself shows the URL to the programs it starts, so a
credential helper is the safer place for it.

A session's pushes, its node branches, the check for its remote branch, the fetch of its
base before a session sync, the fetch of a review's branches, and the repository the
forge CLIs act on reach `origin` only at the addresses Agentty recorded when it made the
session's worktree, before any agent worked in it. Changing `origin`'s address or push
address later does not move them, and node branches wait while the session's `origin`
names another address. A local path inside the project or among the sessions' worktrees,
where other sessions' agents write, is not recorded. A session with no record reads
`origin` at its first push and refuses an address on your machine at that point, a local
path or an SSH address on `localhost` or on a loopback or unspecified IP address in any
spelling, such as `127.1`, `0x7f.1`, or `::ffff:127.0.0.1`, because a push to a
repository on your machine runs its hooks there. Agentty does not resolve host names or
list interfaces, so a name that only resolves to loopback, or the address of another of
your network interfaces, is not recognized. A branch published to a remote other than
`origin` is not pushed again.

Every address must be HTTPS, SSH, or an absolute local path. A push goes to each push
address in turn and stops at the first that fails, naming it and the addresses that
already took it. The remote-tracking branch moves to the pushed commit only from the
commit it held before the push, so a fetch that moved it meanwhile keeps its commit.

Syncing your project's checked-out branch and the background fetch read `origin`'s
addresses from the repository's configuration as they start, with its
`url.<base>.insteadOf` rules applied, and reach only those: the sync pulls the branch of
the same name from the fetch address and pushes to the branch of the same name at each
push address. A `pushRemote` or `remote.pushDefault` does not apply. A branch tracking a
branch of another name on `origin` is neither pulled nor pushed, and one tracking
another remote keeps its upstream. An `origin` on your machine, a local path or an SSH
address on `localhost` or a loopback IP address, is refused for them, since a push there
runs that repository's hooks. Agents in the sessions' worktrees share the project's
configuration and can change `origin`'s address, so check it with `git remote -v` before
syncing when a session touched it.

<a id="usage-forge-authentication-forge-cli-environment"></a> `gh` and `glab` run in a
new empty directory outside the session's worktree, never in it, and name the repository
and its host on their command line instead. The directory is made under
`~/.agentty/tmp/forge` (or `$AGENTTY_ROOT/tmp/forge`), a folder only you can open, and
never under the system temporary directory, which agent sandboxes can write: an agent
that could write the folder could swap a directory for a link into its worktree before
the command starts. Agentty creates the folder readable by you alone and refuses to run
the forge CLIs while it is a link or open to other users. This holds while no agent can
write inside the Agentty root, which the sandboxes of Agentty's agents do not allow;
running an agent without a sandbox, or granting it that folder, removes the protection.
Both programs start `git` for some commands, and `git` reads the repository around its
working directory, where an agent can write `core.sshCommand`, `credential.helper`,
`url.<base>.insteadOf`, `include.path`, and hooks. Their environment points `GIT_DIR` at
a repository that does not exist, drops `GIT_WORK_TREE` and the other variables that
point `git` at a repository, stops `git` from climbing out of that directory into one,
and turns off the system-wide Git configuration with `GIT_CONFIG_NOSYSTEM`. Your own
`gh` or `glab` login and your global Git configuration apply, except for `includeIf`
conditions on the repository's path, which the empty directory never matches. A setting
that only a repository's own configuration held, such as a `credential.helper` in
`.git/config`, does not reach them: put it in your global configuration, as above.

Every call goes to the host of the repository's recorded remote, whatever your
environment holds: a `GH_HOST` or `GITLAB_HOST` exported in your shell does not redirect
Agentty's calls. `gh` gets the host in `GH_HOST`, in the repository it is given
(`github.com/owner/repo`), and in `--hostname`; `glab` gets it in `GITLAB_HOST` and the
repository's address. Sign in to that host with `gh auth login` or `glab auth login`, as
above.
