+++
title = "Limits and Spend"
description = "The limits each Agentty Vision review runs under, their defaults, and what bounds the spend across pull requests: the triggers, the concurrency group, and the provider's spend limit."
weight = 2
+++

<a id="vision-limits"></a> Every review runs under five limits, which the action's
inputs set. They hold per review: Vision keeps no state between runs, so nothing in it
adds up the spend across pull requests.

<!-- more -->

## Per-Review Limits

<a id="vision-limits-review"></a>

| Input            | Default   | What it bounds                                                           |
| ---------------- | --------- | ------------------------------------------------------------------------ |
| `cost-limit`     | `250000`  | What one review may cost, in millionths of a US dollar: 0.25 US dollars. |
| `max-turns`      | `24`      | Requests to the model one review may make.                               |
| `context-tokens` | `128000`  | Tokens of context the review's conversation keeps within.                |
| `max-diff-bytes` | `1048576` | The largest diff reviewed, in bytes: 1 MiB.                              |
| `time-limit`     | `540`     | Seconds the model may take, at most 3,600.                               |

- A review that reaches its cost, turn, context, or time limit fails, posts nothing, and
  fails the job.
- A pull request whose diff is larger than `max-diff-bytes` gets no review: no model
  call, and the job passes with a notice.
- The cost limit counts the model's list prices. A model without list prices runs under
  the other four limits alone, as
  [Models and the Data-Use Notice](@/docs/vision/models.md#vision-models-choice)
  describes.
- The tools bound every listing, file read, and search result they return, so a large
  repository does not grow a review past its limits.
- The job's `timeout-minutes` bounds the whole job, the source build included.

## Spend Across Pull Requests

<a id="vision-limits-spend"></a>

Nothing in Vision caps the spend of a day or a month. Three things bound it:

- **The triggers.** `opened` reviews each pull request once. `synchronize` reviews every
  push, and each one costs a review; a
  [required check](@/docs/vision/setup.md#vision-setup-check) needs it. Forks and bots
  never start one, so only people who can push to the repository do.
- **The `concurrency` group.** One run per pull request at a time, and a rerun on a head
  commit Vision already reviewed posts nothing and calls no model.
- **The provider's spend limit.** Set a monthly budget or a hard limit on the model
  provider's account that holds the key. It is the only bound on the total.

A key used only by Vision keeps its spend apart from other work, so the provider's usage
page shows what the reviews cost. The job summary of each run shows that review's cost.
