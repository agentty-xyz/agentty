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

<a id="usage-forge-authentication-node-publishing"></a> Publishing a session's node
branches, which Agentty asks you to
[allow once per session](@/docs/usage/graph-proposals.md#usage-node-publishing), uses
the same two CLIs: `gh` signed in to the remote's host for GitHub, `glab` for GitLab.
Node calls on GitLab are refused below the
[minimum versions](#usage-forge-authentication-gitlab-versions) of GitLab 15.6.0 and
`glab` 1.133.0; `gh` has no minimum Agentty checks.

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
[GitHub stack](@/docs/usage/graph-proposals.md#usage-node-pull-request-stacks) needs the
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

<a id="usage-forge-authentication-gitlab-nodes"></a> The merge requests of graph nodes
are opened, read, and changed with `glab`, so the token it signs in with needs the `api`
scope. Each is opened as a draft, and keeps its source branch when it merges, whatever
the project's setting, so merge requests built on it keep their base.

<a id="usage-forge-authentication-gitlab-versions"></a> Calls for the pull requests of
graph nodes need GitLab 15.6.0 or newer on the server and `glab` 1.133.0 or newer, the
versions they were checked against. After authentication, Agentty reads both versions
before its first such call for a host and keeps the answer until it exits. A node call
is refused when either version is older or cannot be read, and the node says its forge
or CLI is too old; a refusal is not kept, so upgrade and retry without restarting
Agentty. The merge request of a session itself is never checked.

## Repository Settings Agentty Ignores

<a id="usage-forge-authentication-repository-settings"></a> Agentty pushes and reads the
remote without the repository's own Git configuration: only your global and system
configuration apply. A credential helper, `core.askPass` program, proxy, or
`core.sshCommand` set in the repository's `.git/config` does not apply to Agentty's
pushes, because an agent can write that file.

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

<a id="usage-forge-authentication-forge-cli-environment"></a> `gh` and `glab` run
outside the worktree with your own login and your global Git configuration, without the
system-wide one, against the host of the recorded remote: a `GH_HOST` or `GITLAB_HOST`
in your shell does not redirect them, and a setting only the repository's `.git/config`
held does not reach them. This holds while no agent can write inside the Agentty root:
running an agent without a sandbox, or granting it that folder, removes the protection.

## Confirming the Remote

<a id="usage-forge-authentication-confirm-remote"></a> Agentty records a session's
`origin` fetch and push addresses once, when it makes the session's worktree. Pushes,
node branches, fetches, and the forge CLIs use only those addresses, so changing
`origin` later does not move them, and node branches wait while the session's `origin`
names another address. When nothing is recorded, the session says that publishing is
unavailable and why, and every push, review request, and node branch refuses with that
reason. A branch published to a remote other than `origin` is not pushed again.

Recording is not consent: nothing is pushed to, or fetched from, the recorded addresses
until you confirm them. When a session whose remote is not confirmed publishes, syncs on
a fetched base, or merges its review request, Agentty asks, in a prompt that shows every
fetch and push address in full, with credentials removed. The prompt warns when an
address is a local path or loopback address, since a push there runs that repository's
hooks, and starts on cancel. When the terminal is too small to show everything, the
prompt asks for a larger one and only cancels.

Confirming makes the addresses the project's confirmed remote, confirms the project's
other sessions that record the same addresses, and survives a restart. When a session
recorded other addresses than the project's confirmed remote, the prompt shows both and
can keep the project's remote instead, unless the session already published. The keys
are listed under [Remote Confirmation](@/docs/usage/keybindings.md#remote-confirmation).

Only the terminal asks. `agentty run` and a
[paired device](@/docs/usage/remote-control.md) never prompt: a request to publish,
merge, or sync from either is refused with a message that names the confirmation, and
node branches wait for it.

Every address must be HTTPS, SSH, or an absolute local path. A push goes to each push
address in turn and stops at the first that fails, naming it and the addresses that
already took it.

Syncing your project's checked-out branch and the background fetch use the project's
confirmed remote, whatever `origin` names now: the sync pulls and pushes the branch of
the same name, so a `pushRemote` or `remote.pushDefault` does not apply. A branch
tracking a branch of another name on `origin` is neither pulled nor pushed, and one
tracking another remote is synced but keeps its upstream. When the project has no
confirmed remote or `origin` names other addresses, the background fetch does nothing,
the status bar says once that `origin` is not confirmed, and `s` asks the question
above, where keeping the confirmed remote syncs with it. An `origin` inside the project
or Agentty's session folders, where agents write, is refused instead of asked about, and
so is a project with no `origin` and no confirmed remote.
