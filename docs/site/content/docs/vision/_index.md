+++
title = "Agentty Vision"
description = "Vision reviews a pull request with a model of your choice and posts one read-only review, from a GitHub Actions job in your own repository."
weight = 5
sort_by = "weight"
template = "docs-page.html"
[extra]
overview = true
+++

<a id="vision-overview"></a> Vision reviews a pull request with a model you choose and
posts one review: what the change does and what it may break, as a comment by default.
It runs as a step of a GitHub Actions job in your own repository, with the job's token
and your model provider's key. It needs no GitHub App, server, database, or queue.

<!-- more -->

Vision has no release yet. Its action builds the `agentty-vision` program from source in
every job, and you pin the action to a commit until a release exists.

| Package          | What it is                                                                        |
| ---------------- | --------------------------------------------------------------------------------- |
| `actions/vision` | The GitHub Action: checks out the head commit, builds the program, and runs it.   |
| `agentty-vision` | The program: `agentty-vision review` reviews one pull request and exits.          |
| `ag-vision`      | The review core: the prompt, the read-only tools, the agent, and the review body. |

## What a Review Does

<a id="vision-review"></a>

1. The job checks out the pull request's head commit, without persisting credentials.
1. The model reads the pull request's title, description, and diff, and the guide files
   at the top of the head commit: `AGENTS.md`, `CLAUDE.md`, and `CONTRIBUTING.md`.
1. While it reviews, the model may list directories, read files, and search text in the
   checked-out head.
1. Vision turns the model's answer into one review and posts it, then writes the
   outcome, the model turns, the tool calls, and the cost to the job's summary.

## What Vision Never Does

<a id="vision-never"></a>

- It never runs the repository's code: there is no shell, no build, and no test. The
  model's three tools only read.
- It never writes to the repository. The only thing it posts is the review.
- Its tools never leave the checked-out tree, follow a symbolic link, or read Git's
  metadata (`.git`), and every result they return is bounded.
- Every string the model writes is rendered inert: each becomes one inline code span, so
  a review can carry no link, image, HTML, heading, mention, or reference.
- It never logs or prints the model key or the GitHub token, and the job summary never
  holds what the review read or wrote.
- It reviews no pull request from a fork and none a bot opened, so no one outside the
  repository can start a paid run.

## Where to Read Next

- [Add Vision to a Repository](@/docs/vision/setup.md): the workflow file, the token's
  permissions, the approval setting, and what the job checks.
- [Models and the Data-Use Notice](@/docs/vision/models.md): choosing a provider and a
  model, a local endpoint, and the sentence every review can lead with.
- [Limits and Spend](@/docs/vision/limits.md): the per-review limits, their defaults,
  and what bounds the spend across pull requests.
- [Configuration](@/docs/vision/configuration.md): every input of the action and setting
  of the program.
