+++
title = "Harness and Router"
description = "Agentty Harness runs an LLM agent in your terminal, your Rust program, or behind a local protocol. ag-router is the model API under it, usable on its own."
weight = 4
sort_by = "weight"
template = "docs-page.html"
[extra]
overview = true
+++

<a id="harness-overview"></a> **Agentty Harness** runs the loop of an LLM agent: it
calls a model, runs the tools the model asks for, and keeps the conversation. Chat with
it in a terminal, embed it as a Rust library, or drive it from Python. **Router** is the
layer under it: one Rust API for chat and embeddings across model providers, which also
works on its own.

<!-- more -->

- The [`ag-harness` command](@/docs/harness/cli.md) is a terminal chat with a model that
  can read a repository, and edit it when you allow that. Use it to try models on your
  code.
- The [`ag-harness` crate](@/docs/harness/library.md) is the Rust library behind the
  command. Use it to put an agent inside your own application.
- [`ag-harness serve`](@/docs/harness/protocol.md) speaks an unstable JSON-RPC protocol
  over standard input and output, and a
  [Python client](@/docs/harness/protocol.md#harness-protocol-python) wraps it. Use them
  to drive the harness from another language.
- The [`ag-router` crate](@/docs/harness/router.md) is the provider layer: structured
  chat, tool calls, and embeddings. Use it to call models without an agent loop.

## What the Harness Gives You

<a id="harness-overview-features"></a>

- **Typed answers.** Every turn ends in JSON checked against your schema, or in plain
  text.
- **Tools are off by default.** A turn uses only the tools you give it: the built-in
  `read`, `write`, and sandboxed `bash`, or your own.
- **Conversations you own.** Sessions live in SQLite or in memory, and resume in any
  process. The provider holds none of their history.
- **Hosted and local models.** Twelve [providers](@/docs/harness/providers.md), one of
  them any OpenAI-compatible server, such as Ollama.

## Start Here

To try it, install the command, export one provider's key, and chat about the current
directory with read-only access:

```sh
brew install agentty-xyz/tap/ag-harness-cli
export OPENAI_API_KEY="your-key"
ag-harness run gpt-6.1-sol --provider openai
```

## Where to Read Next

- [Command-Line Chat](@/docs/harness/cli.md): install, sessions, chat commands,
  defaults, and tracing.
- [Providers and Local Servers](@/docs/harness/providers.md): keys, endpoints, plan
  sign-in, and local models.
- [Rust Library](@/docs/harness/library.md): a first typed answer, sessions, tools,
  approvals, and the sandbox.
- [Serve Protocol and Python Client](@/docs/harness/protocol.md): the harness from other
  languages.
- [Router](@/docs/harness/router.md): `ag-router` on its own, with embeddings.
- [Harness Design](@/docs/harness/design.md): the agent loop, context fitting, and the
  boundaries between the parts.
