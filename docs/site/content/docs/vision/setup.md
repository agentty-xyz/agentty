+++
title = "Add Vision to a Repository"
description = "Add the Agentty Vision workflow and a model secret to a GitHub repository, grant the token its permissions, allow approvals when you want them, and read what the Agentty Vision check says."
weight = 0
+++

<a id="vision-setup"></a> This guide adds Vision to one GitHub repository: one workflow
file and one secret. It uses placeholders such as `<provider>/<model>`; replace each
with your own value.

<!-- more -->

## Before You Start

<a id="vision-setup-prerequisites"></a>

- A model provider's API key, or an OpenAI-compatible endpoint the runner can reach, as
  [Models and the Data-Use Notice](@/docs/vision/models.md) describes.
- A runner with `rustup`, such as GitHub's `ubuntu-latest`. Vision has no release yet,
  so the action builds `agentty-vision` from source in every job, with the toolchain of
  the commit you pin; the build can take ten minutes or more on a small runner, so keep
  the job's `timeout-minutes` above the build plus the review's `time-limit`.
- A full commit hash of the `agentty-xyz/agentty` repository to pin the action to.

## Add the Model Secret

<a id="vision-setup-secret"></a>

In the repository's **Settings**, under **Secrets and variables**, **Actions**, add a
repository secret named `VISION_API_KEY` that holds the model provider's key. The
workflow passes it to the action, and Vision never logs or prints it. An
`openai-compatible` endpoint that takes requests without a key needs no secret.

## Add the Workflow

<a id="vision-setup-workflow"></a>

Commit `.github/workflows/vision.yml` to the default branch:

{% raw %}

```yaml
name: Agentty Vision

on:
  pull_request:
    types: [opened]

permissions:
  contents: read
  pull-requests: write

concurrency:
  group: vision-${{ github.event.pull_request.number }}

jobs:
  vision:
    name: Agentty Vision
    runs-on: ubuntu-latest
    timeout-minutes: 60
    steps:
      - uses: agentty-xyz/agentty/actions/vision@<commit>
        with:
          model: <provider>/<model>
          api-key: ${{ secrets.VISION_API_KEY }}
```

{% endraw %}

The next pull request someone opens from a branch of the repository gets a review.

- `on: pull_request` with `types: [opened]` reviews each pull request once, when it is
  opened. To review again on each push, or when a draft becomes ready, add `synchronize`
  or `ready_for_review` to `types` and to the action's `actions` input, such as
  `actions: opened,ready_for_review`. Each push then costs a review.
- `permissions` gives the job's token only what Vision uses: `contents: read` to check
  out the head commit and `pull-requests: write` to read the pull request and post the
  review.
- `concurrency` keeps one run per pull request at a time.
- The job's name is the name of its check, `Agentty Vision`.

## Add No Other Step

<a id="vision-setup-no-build"></a>

Keep the action the job's only step. The action checks out the pull request's head into
`.agentty-vision` as data for the review to read, and nothing in the job runs it. A
build or test step in the same job would run the pull request's code on the review's
runner, with a token that can write reviews, where it could change what the review reads
or posts. Build and test in a separate workflow.

## Comment or Approve

<a id="vision-setup-approve"></a>

Vision posts its review as a comment by default. With `approve: true`, it posts an
approval instead:

{% raw %}

```yaml
- uses: agentty-xyz/agentty/actions/vision@<commit>
  with:
    model: <provider>/<model>
    api-key: ${{ secrets.VISION_API_KEY }}
    approve: true
```

{% endraw %}

The job's token may approve only when the repository allows it. In the repository's
**Settings**, under **Actions**, **General**, **Workflow permissions**, turn on **Allow
GitHub Actions to create and approve pull requests**. The setting is off by default for
a new repository; in an organization, the repository inherits the organization's
setting, which an owner changes in the organization's settings. Without it, an approval
fails and the job fails with it.

Vision's review is a model's reading of the change, not a person's. Weigh that before
you let its approval count toward a branch's required reviews.

## Pull Requests That Get No Review

<a id="vision-setup-skips"></a>

The job passes without a review, and says why in a notice, when the pull request:

- comes from a fork;
- was opened by a bot;
- is a draft or closed;
- already has Vision's review of its head commit;
- had a push after the job checked out its head, so the checked-out tree is not the
  head;
- has a diff larger than `max-diff-bytes`, as
  [Limits and Spend](@/docs/vision/limits.md) describes, or one too large for GitHub to
  return;
- ran on an action that `actions` does not list.

Under `pull_request`, GitHub gives a fork's job a read-only token and no secrets, so it
could neither call the model nor post. Vision has no `pull_request_target` mode, and the
action refuses that event: it would hand a write token and the model key to a job that
checks out a stranger's code. Only people who can push branches to the repository start
a review, and with it, a model bill.

## Read the Check

<a id="vision-setup-check"></a>

The `Agentty Vision` job is the check. It passes when the review is posted or the pull
request gets none, and fails when the review fails: when a GitHub or model request
fails, the model returns no valid review, or the review reaches one of its
[limits](@/docs/vision/limits.md). The job's summary shows the outcome, a link to the
review, and the run's model turns, tool calls, and cost, never what the review read or
wrote.

Rerunning a failed job is safe. Every review ends with a hidden marker of the head
commit it reviews, and a rerun that finds Vision's review of that commit posts nothing.

Leave the check optional with the `opened` trigger. GitHub matches a required check
against the pull request's current head, and a head pushed after the pull request opened
has no `Agentty Vision` run, so a required check would wait on it and block the merge.
To make the check required, run Vision on every head: add `synchronize`,
`ready_for_review`, and `reopened` to `types` and to the `actions` input. Every push
then costs a review, as [Limits and Spend](@/docs/vision/limits.md#vision-limits-spend)
describes, and a failed model request holds the merge back until someone reruns the job.

## Run One Vision per Repository

<a id="vision-setup-one-reviewer"></a>

Vision finds its earlier review by its marker and by the account that posted it, which
is `github-actions[bot]` with the job's token. Another Vision that posts as a different
account, such as one installed as a GitHub App, does not see those reviews: a repository
that runs both gets two reviews of every pull request. Pick one.

To post as another account, pass a fine-grained personal access token or a GitHub App's
token as `github-token`, and its login as `reviewer`, so a rerun finds the review that
login posted.

## Try a Review Locally

<a id="vision-setup-local"></a>

Install the program from a checkout of the repository, with the pinned toolchain:

```bash
git clone https://github.com/agentty-xyz/agentty.git
cd agentty
cargo install --locked --path apps/vision
```

Then check out the pull request's head commit alone, in a directory of its own, and
print its review instead of posting it. Every file under `--tree` may reach the model's
provider, so never point it at a working copy that holds untracked or ignored files,
such as `.env`, credentials, or build output:

```bash
git fetch origin pull/<number>/head
git worktree add --detach /tmp/vision-head FETCH_HEAD
read -rs VISION_API_KEY && export VISION_API_KEY
GITHUB_TOKEN=$(gh auth token) VISION_MODEL=<provider>/<model> \
  agentty-vision review --repository <owner>/<name> --pull-request <number> \
  --tree /tmp/vision-head --head-sha "$(git rev-parse FETCH_HEAD)" --dry-run
git worktree remove /tmp/vision-head
```

`read -rs` takes the key without echoing it or keeping it in the shell's history. A dry
run reads the pull request and calls the model, so it costs what a review costs, but
posts nothing.
