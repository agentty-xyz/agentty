# Agentty Vision action

This composite action runs [Agentty Vision](../../apps/vision/README.md) in a GitHub
Actions job: a model of your choice reviews the pull request that started the job and
posts one read-only review, as a comment by default.

The action checks out the pull request's head commit into `.agentty-vision` without
persisting credentials, builds `agentty-vision` from the action's own source, and runs
`agentty-vision review`. The review reads the head and never runs it.

## Use

Add one workflow file, such as `.github/workflows/vision.yml`, and one repository secret
with the model's API key:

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

- Agentty Vision has no release yet: pin the action to a full commit hash. Each run
  builds `agentty-vision` from source first, which can take ten minutes or more on a
  small runner; the job's timeout leaves room for the build and the review's
  `time-limit`.
- Add no other step to the job. The checked-out head is data the review reads, never
  code the job runs.
- The job is the `Agentty Vision` check: it fails when the review fails, and passes when
  the review is posted or the pull request gets none.
- Only `pull_request` runs the action; it refuses any other event, `pull_request_target`
  included. A pull request from a fork or one a bot opened gets no review and no build.

## Inputs

Each input sets the `agentty-vision review` setting of the same name, which
[its README](../../apps/vision/README.md#settings) describes, with the same default
except where the table below differs.

| Input            | Default                                        |
| ---------------- | ---------------------------------------------- |
| `model`          | none: required                                 |
| `github-token`   | the job's token, which needs no secret         |
| `github-api-url` | the job's API, on GitHub Enterprise Server too |

The others are `api-key`, `base-url`, `approve`, `notice`, `reviewer`, `actions`,
`cost-limit`, `max-turns`, `context-tokens`, `max-diff-bytes`, `time-limit`, and
`dry-run`.

An approval with the job's token needs the repository's or organization's setting that
lets GitHub Actions create and approve pull requests, which is off by default.

The limits hold per review. Bound the spend across pull requests with the model
provider's own spend limit; the workflow's `concurrency` group and the `opened` trigger
keep repeated runs down, and a rerun on a head already reviewed posts nothing.
