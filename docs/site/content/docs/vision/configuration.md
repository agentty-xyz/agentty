+++
title = "Configuration"
description = "Every input of the Agentty Vision action, the agentty-vision review setting it sets, and the flags that only a run outside the action uses."
weight = 3
+++

<a id="vision-config"></a> The action sets each input as the `agentty-vision review`
setting beside it. Outside the action, give the program each setting as its flag or its
environment variable; a flag overrides its variable. A refused value stops the run with
a message that names the setting and never quotes the key, the token, or the base URL.
An empty value counts as unset, as GitHub Actions passes an input left unset, so a
setting with a default takes it. `agentty-vision review --help` prints the same
reference.

<!-- more -->

## Action Inputs

<a id="vision-config-inputs"></a>

| Input            | Variable                | Default               | Meaning                                                                                            |
| ---------------- | ----------------------- | --------------------- | -------------------------------------------------------------------------------------------------- |
| `model`          | `VISION_MODEL`          | required              | The [model](@/docs/vision/models.md#vision-models-choice), as `provider/model`.                    |
| `api-key`        | `VISION_API_KEY`        | none                  | The model API's key, needed once a pull request gets a review; `openai-compatible` may go without. |
| `base-url`       | `VISION_BASE_URL`       | the provider's own    | The model API's base URL; `qwen` needs one.                                                        |
| `approve`        | `VISION_APPROVE`        | `false`               | Post an [approval](@/docs/vision/setup.md#vision-setup-approve) instead of a comment.              |
| `notice`         | `VISION_NOTICE`         | none                  | The [sentence](@/docs/vision/models.md#vision-models-notice) every review leads with.              |
| `github-token`   | `GITHUB_TOKEN`          | the job's token       | The token that reads the pull request and posts the review.                                        |
| `reviewer`       | `VISION_REVIEWER`       | `github-actions[bot]` | The login `github-token` posts as, by which a rerun finds its review.                              |
| `github-api-url` | `GITHUB_API_URL`        | the job's API         | GitHub's REST API, or a GitHub Enterprise Server's.                                                |
| `actions`        | `VISION_ACTIONS`        | `opened`              | The `pull_request` actions to review, separated by commas.                                         |
| `cost-limit`     | `VISION_COST_LIMIT`     | `250000`              | A [limit](@/docs/vision/limits.md#vision-limits-review), in millionths of a dollar.                |
| `max-turns`      | `VISION_MAX_TURNS`      | `24`                  | A limit of model requests.                                                                         |
| `context-tokens` | `VISION_CONTEXT_TOKENS` | `128000`              | A limit of context tokens, from 16,000 to 2,000,000.                                               |
| `max-diff-bytes` | `VISION_MAX_DIFF_BYTES` | `1048576`             | The largest diff reviewed, in bytes.                                                               |
| `time-limit`     | `VISION_TIME_LIMIT`     | `540`                 | Seconds the model may take, from 1 to 3,600.                                                       |
| `dry-run`        | none                    | `false`               | Print the review in the job's log instead of posting it.                                           |

Each input's flag has the input's name, such as `--max-turns` for `max-turns`;
`--approve` and `--dry-run` take no value.

A model API or GitHub API over plain `http` at a loopback address is reached directly
when a proxy is configured, such as with `HTTP_PROXY`; every other address follows the
proxy settings of the environment. A redirect from such a GitHub API to another host is
not followed, and the request fails with the redirect's status.

## Program Flags

<a id="vision-config-program"></a>

A GitHub Actions job sets these itself; a run outside a job names the pull request and
the checkout with them instead.

| Flag             | Variable              | Meaning                                                                            |
| ---------------- | --------------------- | ---------------------------------------------------------------------------------- |
| `--tree`         | `VISION_TREE`         | The checked-out head commit the review reads.                                      |
| `--head-sha`     | `VISION_HEAD_SHA`     | The commit the tree holds; a pull request whose head moved past it gets no review. |
| `--event`        | `GITHUB_EVENT_PATH`   | The `pull_request` event file that names the pull request.                         |
| `--event-name`   | `GITHUB_EVENT_NAME`   | The event's name, which must be `pull_request`.                                    |
| `--step-summary` | `GITHUB_STEP_SUMMARY` | The file the outcome and the run's figures are appended to.                        |
| `--repository`   | none                  | `owner/name`, with `--pull-request`, instead of an event file.                     |
| `--pull-request` | none                  | The pull request's number, with `--repository`.                                    |

## Exit Status

<a id="vision-config-exit"></a>

| Status | Meaning                                                          |
| ------ | ---------------------------------------------------------------- |
| `0`    | The review was posted or printed, or the pull request gets none. |
| `1`    | The review failed.                                               |
| `2`    | A setting or the event is invalid.                               |
