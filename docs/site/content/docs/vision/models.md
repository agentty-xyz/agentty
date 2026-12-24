+++
title = "Models and the Data-Use Notice"
description = "Choose the model that reviews as provider/model, run it on a local OpenAI-compatible endpoint, and lead every review with a sentence on what the provider may do with what it reads."
weight = 1
+++

<a id="vision-models"></a> Vision reviews on a model you choose. It has no default
model: the action's `model` input is required, and a model setting given only in part
stops the run with a message that names the setting to fix.

<!-- more -->

## Choose a Model

<a id="vision-models-choice"></a>

Write the model as `provider/model`, such as `openai/<model>`. The provider is one of
the [`ag-harness`](@/docs/agents/harness.md#backends-harness) providers that take an API
key: `anthropic`, `deepseek`, `gemini`, `kimi`, `minimax`, `muse`, `openai`,
`openai-compatible`, `qwen`, `tencent`, or `zai`. A provider that signs a person in is
refused.

- Every provider but `openai-compatible` needs its key in `api-key`.
- Every provider but `qwen` has an endpoint of its own; `base-url` replaces it, and
  `qwen` needs one.
- The model must call tools and hold at least `context-tokens` of context.
- A model the harness's catalog lists has list prices, so the review's cost is known and
  its cost limit applies. Any other model runs under the other
  [limits](@/docs/vision/limits.md) alone, and the job summary shows its cost as not
  priced.
- A Gemini model reached through a gateway such as OpenRouter, named
  `gemini/google/<model>` with `base-url` set to the gateway, is the listed `<model>`
  with its prices and reasoning levels.

## Use a Local Model

<a id="vision-models-local"></a>

`openai-compatible` reaches any server that speaks the OpenAI chat API, such as a model
server on a self-hosted runner:

```yaml
- uses: agentty-xyz/agentty/actions/vision@<commit>
  with:
    model: openai-compatible/<model>
    base-url: http://127.0.0.1:<port>/v1
```

A server that takes requests without a key needs no `api-key`. `base-url` must be an
`https` address, or plain `http`, without credentials, a query, or a fragment. With a
key, plain `http` is allowed only to a loopback address, so the key never crosses a
network unencrypted. GitHub's hosted runners cannot reach a server on your machine: use
a self-hosted runner, or an `https` endpoint the runner can reach.

## What the Provider Receives

<a id="vision-models-data"></a>

The model's provider receives the pull request's title, description, and diff, the guide
files at the top of its head commit, and every file, listing, and search result the
model asks for while it reviews. It receives no token: the model never sees the model
key or the GitHub token. Choose a provider whose terms fit the code the repository
holds.

## Lead Reviews with a Notice

<a id="vision-models-notice"></a>

The `notice` input is one sentence every review leads with, as `**Notice:**` and the
sentence, which the job's outcome also carries. Use it to tell authors what the provider
may do with what the review reads, such as when the chosen tier lets the provider train
on it:

{% raw %}

```yaml
- uses: agentty-xyz/agentty/actions/vision@<commit>
  with:
    model: <provider>/<model>
    api-key: ${{ secrets.VISION_API_KEY }}
    notice: <Provider> may use the code this review reads to train its models.
```

{% endraw %}

Vision adds no notice of its own. An empty `notice` leaves it out.
