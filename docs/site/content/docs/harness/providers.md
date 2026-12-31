+++
title = "Providers and Local Servers"
description = "Connect ag-harness to a model: each provider's API key and endpoint, the ChatGPT plan sign-in, and local servers such as Ollama, llama.cpp, LM Studio, and vLLM."
weight = 1
aliases = [ "/docs/agents/harness/"]
+++

<a id="harness-providers"></a> The harness reaches a model through one of twelve
providers. Each reads its key and endpoint from environment variables, in the
[command](@/docs/harness/cli.md) and in the [library](@/docs/harness/library.md) alike.

<!-- more -->

## Providers

<a id="harness-providers-table"></a> Pass the ID to `ag-harness run --provider`. Where a
model is named as `provider/model`, it is the part before the slash:

| Provider     | ID                  | Credentials                           | Endpoint variable                     | Default endpoint                                          |
| ------------ | ------------------- | ------------------------------------- | ------------------------------------- | --------------------------------------------------------- |
| Muse         | `muse`              | `MODEL_API_KEY`                       | Optional `MODEL_API_BASE_URL`         | `https://api.meta.ai/v1`                                  |
| Kimi         | `kimi`              | `KIMI_API_KEY`                        | Optional `KIMI_BASE_URL`              | `https://api.moonshot.ai/v1`                              |
| Qwen         | `qwen`              | `DASHSCOPE_API_KEY`                   | Required `DASHSCOPE_BASE_URL`         | None                                                      |
| DeepSeek     | `deepseek`          | `DEEPSEEK_API_KEY`                    | Optional `DEEPSEEK_BASE_URL`          | `https://api.deepseek.com`                                |
| Z.ai         | `zai`               | `ZAI_API_KEY`                         | Optional `ZAI_BASE_URL`               | `https://api.z.ai/api/paas/v4`                            |
| MiniMax      | `minimax`           | `MINIMAX_API_KEY`                     | Optional `MINIMAX_BASE_URL`           | `https://api.minimax.io/anthropic/v1`                     |
| Tencent      | `tencent`           | `TOKENHUB_API_KEY`                    | Optional `TOKENHUB_BASE_URL`          | `https://tokenhub-intl.tencentcloudmaas.com/v1`           |
| Gemini       | `gemini`            | `GEMINI_API_KEY`                      | Optional `GEMINI_BASE_URL`            | `https://generativelanguage.googleapis.com/v1beta/openai` |
| OpenAI       | `openai`            | `OPENAI_API_KEY`                      | Optional `OPENAI_BASE_URL`            | `https://api.openai.com/v1`                               |
| ChatGPT plan | `chatgpt`           | [Sign-in](#harness-providers-chatgpt) | Optional `CHATGPT_BASE_URL`           | `https://api.openai.com/v1`                               |
| Anthropic    | `anthropic`         | `ANTHROPIC_API_KEY`                   | Optional `ANTHROPIC_BASE_URL`         | `https://api.anthropic.com/v1`                            |
| Local server | `openai-compatible` | Optional `OPENAI_COMPATIBLE_API_KEY`  | Optional `OPENAI_COMPATIBLE_BASE_URL` | `http://127.0.0.1:11434/v1`                               |

Hosted providers bill the key's account at their API rates, and the ChatGPT plan counts
against your subscription. A model server on your own machine costs nothing to call.

### Endpoints

<a id="backends-harness-base-urls"></a> <a id="harness-providers-base-urls"></a> One
rule covers every endpoint in the table and `ag-harness --base-url`: with a key or a
sign-in, the URL must use `https`, or plain `http` to `localhost` or a loopback IP
address. Without a key, plain `http` works to any address. A refused URL sends nothing,
and the error names the variable or option to change. For a server on another machine
that needs a key, do one of these:

- Serve it over `https`.
- Open an SSH tunnel and use its local end: `ssh -N -L 8000:127.0.0.1:8000 <host>`, then
  `http://127.0.0.1:8000/v1`.
- Run the server without a key, and leave the key unset.

`CHATGPT_AUTH_URL`, which replaces OpenAI's authorization server for the ChatGPT
sign-in, follows the same rule.

A plain `http` loopback address, of a model server or in `CHATGPT_AUTH_URL`, is reached
directly when a proxy is configured, such as with `HTTP_PROXY`; every other request
follows the proxy settings of the environment.

### Reasoning Effort

<a id="harness-providers-effort"></a> Every effort, from `low` to `max`, is accepted: a
model that takes fewer receives one it supports in its place, and a model without an
effort control, such as a local one, uses its server's default. The
[router guide](https://github.com/agentty-xyz/agentty/blob/main/crates/ag-router/docs/guide.md)
says what each provider is sent.

## Hosted Providers

<a id="harness-providers-notes"></a>

- **Kimi**: the default is Moonshot AI's international endpoint; set `KIMI_BASE_URL` to
  `https://api.moonshot.cn/v1` for the mainland platform.
- **Z.ai**: reported costs assume the international list prices; the mainland platform,
  `https://open.bigmodel.cn/api/paas/v4`, has its own accounts and prices.
- **MiniMax**: served through its Anthropic-compatible API.
- **Tencent TokenHub**: reported costs assume the international list prices, and keys
  from its Guangzhou site do not work on the international one.
- **Gemini**: use a Google AI Studio key; costs assume the Standard paid tier's prices.
- **Muse**: Meta may train on what you send to `muse-spark-1.3-contributor`.

### OpenAI

<a id="backends-harness-openai"></a> <a id="harness-providers-openai"></a> OpenAI models
run through the Responses API with a paid OpenAI Platform key, billed to the key's
organization:

```sh
OPENAI_API_KEY=sk-... ag-harness run gpt-6.1-sol --provider openai
```

Each request resends the session history, billed at OpenAI's cached-input rate where
cached. A prompt over 272,000 tokens, which long sessions can reach, costs twice the
input rate, and on the GPT-6.2 models also one and a half times the output rate.
Reported costs include this only for the GPT-6.2 models.

### ChatGPT Plan

<a id="backends-harness-chatgpt"></a> <a id="harness-providers-chatgpt"></a> The
`chatgpt` provider uses the same API billed to your ChatGPT plan instead of API credits.
Sign in once:

```sh
ag-harness login chatgpt
ag-harness run gpt-6.1-sol --provider chatgpt
```

`login` opens "Sign in with ChatGPT" in your browser, registers Agentty with OpenAI on
first use, and stores the sign-in, which refreshes itself, at
`~/.agentty/auth/chatgpt.json`, readable only by you. `AGENTTY_ROOT` replaces
`~/.agentty`, and `CHATGPT_AUTH_FILE` names another file. The library reads only
`CHATGPT_AUTH_FILE`, or the file its host names.

Requests count against the plan's usage limits. When a limit is reached, they fail until
it resets; they never fall back to an API key.

### Anthropic

<a id="backends-harness-claude"></a> <a id="harness-providers-claude"></a> Claude models
run through the Messages API with a Claude Console key, billed to its organization at
API rates, never to a Claude subscription:

```sh
ANTHROPIC_API_KEY=sk-ant-... ag-harness run claude-opus-5-5 --provider anthropic
```

- `ANTHROPIC_BASE_URL` also accepts the origin alone, such as
  `https://api.anthropic.com`, as Anthropic's SDKs and Claude Code read it.
- Each request resends the session history, billed at Anthropic's cache-read rate where
  cached. A Claude Haiku request whose prompt exceeds 100,000 tokens, cached tokens
  included, costs five times its listed rates; reported costs include it.
- When fitting a long session to the context window rewrites earlier turns, Anthropic
  may refuse the reasoning recorded after them: always for Claude Fable, and for the 5.5
  models only on API keys of organizations created on or after August 31, 2026. The
  harness then has the API drop that reasoning, re-sending a refused 5.5 request once,
  and the model continues without it.

## Local and Self-Hosted Models

<a id="backends-harness-local"></a> <a id="harness-providers-local"></a>
`openai-compatible` reaches any server that speaks the OpenAI Chat Completions API. The
default endpoint is Ollama's. Ollama loads models with a 4,096-token window unless told
otherwise, and silently drops the start of longer requests, so raise it and tell the
harness the same number:

```sh
OLLAMA_CONTEXT_LENGTH=40960 ollama serve
```

```sh
OPENAI_COMPATIBLE_CONTEXT_WINDOW=40960 ag-harness run qwen3:latest --provider openai-compatible
```

| Variable                              | Default                     | Meaning                                   |
| ------------------------------------- | --------------------------- | ----------------------------------------- |
| `OPENAI_COMPATIBLE_BASE_URL`          | `http://127.0.0.1:11434/v1` | Endpoint including `/v1`                  |
| `OPENAI_COMPATIBLE_API_KEY`           | None                        | Bearer token, such as vLLM's `--api-key`  |
| `OPENAI_COMPATIBLE_CONTEXT_WINDOW`    | `32768`                     | Tokens the server runs the model with     |
| `OPENAI_COMPATIBLE_MAX_OUTPUT_TOKENS` | A quarter of the window     | Tokens reserved for each response, ≤ 8192 |
| `OPENAI_COMPATIBLE_REPORTED_COST`     | `1`                         | `0` ignores the cost the endpoint reports |

- **Model.** It must support tool calls. Reasoning models that write `<think>` blocks
  into their reply, such as DeepSeek-R1, work as they are: the harness drops the
  reasoning and accepts a plain-text reply as the answer.
- **Endpoint.** Typical base URLs are `http://127.0.0.1:8080/v1` for llama.cpp's
  `llama-server`, `http://127.0.0.1:1234/v1` for LM Studio, and
  `http://127.0.0.1:8000/v1` for vLLM. The URL takes no user name, password, query, or
  fragment. A server on another machine that needs a key follows
  [the rule for endpoints](#harness-providers-base-urls).
- **Context window.** The harness budgets input for these models with a 50% margin. A
  Rust host can ask the server for its window instead of declaring it; see "Models" in
  the
  [library guide](https://github.com/agentty-xyz/agentty/blob/main/crates/ag-harness/docs/guide.md).
- **Cost.** These models have no list price. When the endpoint reports what it charged,
  as a gateway such as OpenRouter does in `usage.cost`, that amount is read as US
  dollars. A response the gateway billed to your own provider key (`is_byok`) shows no
  cost. For a gateway that reports credits or another currency, set
  `OPENAI_COMPATIBLE_REPORTED_COST` to `0` or `false`.
