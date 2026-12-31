+++
title = "Command-Line Chat"
description = "Install the ag-harness command, chat with a model about a repository, resume sessions, switch models, and export traces."
weight = 0
+++

<a id="harness-cli"></a> `ag-harness` is a terminal chat with a model that can read a
repository, and edit it when you allow that. Its sessions are saved, so you can resume
them later.

<!-- more -->

## Install

<a id="harness-cli-install"></a> Prebuilt binaries for macOS and Linux come from
Homebrew or the installer script:

```sh
brew install agentty-xyz/tap/ag-harness-cli
```

or

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/agentty-xyz/agentty/releases/latest/download/ag-harness-cli-installer.sh | sh
```

The `ag-harness-cli` package on crates.io is an old version. To build the current source
instead, run `cargo install --locked --path apps/ag-harness-cli` in a checkout of the
[repository](https://github.com/agentty-xyz/agentty).

## Start a Chat

<a id="harness-cli-start"></a> Export your provider's key and name a model. Muse is the
default provider; `--provider` selects another one:

```sh
export MODEL_API_KEY="your-key"
ag-harness run muse-spark-1.3
```

The chat may read the current directory. More ways to start one:

```sh
# Start a named session, and resume it later
ag-harness run muse-spark-1.3 --session review-42
ag-harness resume review-42

# Allow the model to edit files
ag-harness run muse-spark-1.3 --allow-write

# Chat about another repository
ag-harness run muse-spark-1.3 --read-dir /path/to/repository

# Let the model compare the worktree with a revision
ag-harness run muse-spark-1.3 --comparison-base main

# Pass the first prompt; with the output redirected, answer it and exit
ag-harness run muse-spark-1.3 "Summarize this repository" > summary.txt

# Use a local Ollama model
ag-harness run qwen3:latest --provider openai-compatible
```

[Providers and Local Servers](@/docs/harness/providers.md) lists every provider with its
key, endpoint, and sign-in, and how to size a local model's context window.
`ag-harness run --help` lists the models each provider is known to serve; other model
IDs your endpoint accepts also work.

## Chat Commands

<a id="harness-cli-commands"></a> Type `/` in the chat to list its commands:

- `/model` lists the cataloged models of every provider with credentials, numbered, with
  their list prices and the roles (`smart`, `cheap`, `fast`, `vision`) whose first
  choice they are.
- `/model <MODEL>` switches later turns to a list number, a role's first choice, a
  `provider/model` pair, a known model ID (of the current provider when it has one), or
  another model ID of the current provider. Role names win over model IDs; use
  `provider/model` for a model named like a role.
- `/usage` shows the session's summed tokens and cost.
- `/history` shows the session's turns: each prompt and answer.
- `/help` shows the commands.

`Ctrl-D` ends the chat.

A switch keeps the completed history, and resuming the session uses the new model. It
needs the target provider's credentials. `--base-url` applies only to the provider it
was given for; other providers read their base URL variable. Reasoning from another
provider's model is replayed as short notes. A model whose `provider/model` exceeds 256
bytes can start a session but cannot be switched to.

## Usage and Cost

<a id="harness-cli-cost"></a> After each answer, `usage:` shows the turn's tokens and
its cost from the model's list prices. These report `cost unavailable`: turns after a
`/model` switch, sessions created before costs were reported, and models without prices,
such as ChatGPT-plan and uncataloged models. A local model has a cost only when its
[endpoint reports one](@/docs/harness/providers.md#harness-providers-local).

If a provider's credentials are set but unusable, such as an unreadable ChatGPT sign-in,
the chat warns and continues without the catalog: `/model` lists no models and no turn
reports a cost.

## Defaults

<a id="harness-cli-defaults"></a>

- The model may only read the repository. `--allow-write` adds edits; the chat never
  runs shell commands.
- Sessions are stored in `~/.ag-harness/db/harness.db`. Set `AG_HARNESS_ROOT`, or pass
  `--database <FILE>`, to choose another location. If `HOME` is unavailable, one of them
  is required.
- The first valid Git in `PATH` is used; `--git-executable <FILE>` overrides it.
- Reasoning effort is `low`, to reduce latency; `--reasoning-effort <LEVEL>` selects
  `medium`, `high`, `xhigh`, or `max`.
- Cataloged models use their documented context windows. Uncataloged hosted models, and
  Qwen models other than the flash ones, are assumed to have a 128,000-token window. For
  a local model,
  [you declare the window](@/docs/harness/providers.md#harness-providers-local). Each
  request replays the most recent turns that fit, and a turn fails once its own tool
  traffic no longer fits.

## Tracing

<a id="harness-cli-tracing"></a> Tracing is off unless `--otlp-endpoint` supplies a
complete OTLP HTTP/protobuf traces URL:

```sh
ag-harness --otlp-endpoint http://localhost:4318/v1/traces run muse-spark-1.3
```

- Each turn exports an `invoke_agent` trace with `chat <model>` and
  `execute_tool <tool>` child spans. They carry timings, model and tool identities,
  finish reasons, and token usage, and never prompts, model output, or tool content.
- A `/v1/traces` URL also exports request duration and token-usage histograms to the
  sibling `/v1/metrics` URL; any other path exports traces only. Endpoint environment
  variables are ignored.
- Authentication headers can come from `OTEL_EXPORTER_OTLP_TRACES_HEADERS` or
  `OTEL_EXPORTER_OTLP_HEADERS`.
- At startup, one line on standard error states where each signal goes. An export
  failure never fails the chat: the first failure of each signal and reason prints a
  line, and a summary follows on exit.
