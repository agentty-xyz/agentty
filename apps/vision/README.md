# Agentty Vision (`agentty-vision`)

Agentty Vision reviews a pull request with a model and posts one review. This package
builds the `agentty-vision` binary, which composes the
[`ag-vision`](../../crates/ag-vision/README.md) review core for a GitHub Actions job:
`agentty-vision review` reviews one pull request and exits.

The review only reads: the model gets the pull request's title, description, and diff,
the guide files of the head commit, and read-only tools over the checked-out head. It
never runs the repository's code. The review says what the pull request changes and what
it may break, as a comment by default.

## Install

Agentty Vision has no release yet. Install it from source:

```sh
cargo install --locked --git https://github.com/agentty-xyz/agentty agentty-vision
```

## Run

The [Agentty Vision action](../../actions/vision/README.md) does all of this in one
workflow step. In a GitHub Actions job on `pull_request` of your own, check out the head
commit without persisting credentials, then run:

```sh
agentty-vision review --tree <checkout>
```

The job's `GITHUB_EVENT_PATH`, `GITHUB_EVENT_NAME`, `GITHUB_TOKEN`, `GITHUB_API_URL`,
and `GITHUB_STEP_SUMMARY` name the pull request, the token, the API, and the summary
file. The token needs `pull-requests: write` to post and `contents: read` to read.

To try it locally, name the pull request and print the review instead of posting it:

```sh
GITHUB_TOKEN=$(gh auth token) VISION_MODEL=<provider>/<model> VISION_API_KEY=<key> \
  agentty-vision review --repository <owner>/<name> --pull-request <number> --tree . --dry-run
```

## Settings

Each flag has the environment variable shown; a flag overrides its variable.
`agentty-vision review --help` describes each one.

| Flag               | Variable                | Default                  | Meaning                                                    |
| ------------------ | ----------------------- | ------------------------ | ---------------------------------------------------------- |
| `--model`          | `VISION_MODEL`          | none                     | `provider/model` of a provider that takes an API key       |
| `--api-key`        | `VISION_API_KEY`        | none                     | The model API's key; `openai-compatible` may go without    |
| `--base-url`       | `VISION_BASE_URL`       | the provider's own       | The model API's base URL; `qwen` needs one                 |
| `--tree`           | `VISION_TREE`           | none                     | The checked-out head commit                                |
| `--head-sha`       | `VISION_HEAD_SHA`       | the event's head commit  | The commit the tree holds                                  |
| `--actions`        | `VISION_ACTIONS`        | `opened`                 | The `pull_request` actions to review, separated by commas  |
| `--approve`        | `VISION_APPROVE`        | off                      | Post an approval instead of a comment                      |
| `--reviewer`       | `VISION_REVIEWER`       | `github-actions[bot]`    | The login the token posts as                               |
| `--notice`         | `VISION_NOTICE`         | none                     | A sentence every review leads with, such as a data-use one |
| `--cost-limit`     | `VISION_COST_LIMIT`     | `250000`                 | Millionths of a US dollar one review may cost              |
| `--max-turns`      | `VISION_MAX_TURNS`      | `24`                     | Model requests one review may make                         |
| `--context-tokens` | `VISION_CONTEXT_TOKENS` | `128000`                 | Tokens of context one review keeps within                  |
| `--max-diff-bytes` | `VISION_MAX_DIFF_BYTES` | `1048576`                | The largest diff reviewed                                  |
| `--time-limit`     | `VISION_TIME_LIMIT`     | `540`                    | Seconds the model may take                                 |
| `--github-token`   | `GITHUB_TOKEN`          | none                     | The token that reads the pull request and posts the review |
| `--github-api-url` | `GITHUB_API_URL`        | `https://api.github.com` | GitHub's REST API, or a GitHub Enterprise Server's         |
| `--event`          | `GITHUB_EVENT_PATH`     | none                     | The `pull_request` event file                              |
| `--event-name`     | `GITHUB_EVENT_NAME`     | none                     | The event's name, which must be `pull_request`             |
| `--step-summary`   | `GITHUB_STEP_SUMMARY`   | none                     | The file the outcome and figures are appended to           |
| `--repository`     | none                    | none                     | `owner/name`, with `--pull-request`, instead of an event   |
| `--pull-request`   | none                    | none                     | The pull request's number, with `--repository`             |
| `--dry-run`        | none                    | off                      | Print the review instead of posting it                     |

An empty value counts as unset, as GitHub Actions passes an input left unset, so a
setting with a default takes it. There is no default model, and a model setting set only
in part refuses to start, naming the setting to fix. The key is required only once a
pull request gets a review, since GitHub gives a fork's or Dependabot's pull request no
secrets and those get none. The key and the token are never logged or printed.

## What a run does

- It reviews only `pull_request` events whose action `VISION_ACTIONS` lists. When
  `GITHUB_EVENT_NAME` is set, even with `--repository`, it refuses every other event,
  `pull_request_target` included.
- It posts no review for a closed or draft pull request, one a bot opened, one from a
  fork, one whose head moved past the checked-out commit, a head commit it already
  reviewed, or a diff larger than the limit; it says why in a notice.
- Every review ends with a hidden marker of its head commit, so a rerun of the job posts
  no second review.
- The step summary carries the outcome, the review's address, and the run's model turns,
  tool calls, and cost, never what the review read or wrote.
- It exits with 0 when the review was posted or printed or the pull request gets none, 1
  when the review failed, and 2 when the settings or the event are invalid.
