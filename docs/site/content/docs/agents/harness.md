+++
title = "Harness Agent"
description = "The built-in ag-harness agent: providers, API keys, sandbox, caches, and long sessions."
weight = 2
+++

<a id="backends-harness"></a> `/model` lists an **ag-harness** agent after the installed
agent CLIs. It runs Agentty's built-in agent loop instead of an external CLI, against a
free local model server or a paid hosted provider. Its models are in
[Harness Models](@/docs/agents/backends.md#harness-models).

<!-- more -->

## Providers

| Provider     | Cost | Key imported from                    | Endpoint                              | Default endpoint                                          |
| ------------ | ---- | ------------------------------------ | ------------------------------------- | --------------------------------------------------------- |
| Local server | Free | Optional `OPENAI_COMPATIBLE_API_KEY` | Optional `OPENAI_COMPATIBLE_BASE_URL` | `http://127.0.0.1:11434/v1`                               |
| Muse         | Paid | `MODEL_API_KEY`                      | Optional `MODEL_API_BASE_URL`         | `https://api.meta.ai/v1`                                  |
| Kimi         | Paid | `KIMI_API_KEY`                       | Optional `KIMI_BASE_URL`              | `https://api.moonshot.ai/v1`                              |
| Qwen         | Paid | `DASHSCOPE_API_KEY`                  | Required `DASHSCOPE_BASE_URL`         | None                                                      |
| OpenAI       | Paid | `OPENAI_API_KEY`                     | Optional `OPENAI_BASE_URL`            | `https://api.openai.com/v1`                               |
| Anthropic    | Paid | `ANTHROPIC_API_KEY`                  | Optional `ANTHROPIC_BASE_URL`         | `https://api.anthropic.com/v1`                            |
| ChatGPT plan | Plan | `ag-harness login chatgpt` sign-in   | Optional `CHATGPT_BASE_URL`           | `https://api.openai.com/v1`                               |
| DeepSeek     | Paid | `DEEPSEEK_API_KEY`                   | Optional `DEEPSEEK_BASE_URL`          | `https://api.deepseek.com`                                |
| Z.ai         | Paid | `ZAI_API_KEY`                        | Optional `ZAI_BASE_URL`               | `https://api.z.ai/api/paas/v4`                            |
| MiniMax      | Paid | `MINIMAX_API_KEY`                    | Optional `MINIMAX_BASE_URL`           | `https://api.minimax.io/anthropic/v1`                     |
| Tencent      | Paid | `TOKENHUB_API_KEY`                   | Optional `TOKENHUB_BASE_URL`          | `https://tokenhub-intl.tencentcloudmaas.com/v1`           |
| Gemini       | Paid | `GEMINI_API_KEY`                     | Optional `GEMINI_BASE_URL`            | `https://generativelanguage.googleapis.com/v1beta/openai` |

<a id="backends-harness-base-urls"></a> One rule covers every endpoint in the table and
`ag-harness --base-url`: with a key or a sign-in, the URL must use `https`, or plain
`http` to `localhost` or a loopback IP address. Without a key, plain `http` works to any
address. A refused URL sends nothing, and the error names the variable or option to
change. For a server on another machine that needs a key, do one of these:

- Serve it over `https`.
- Open an SSH tunnel and use its local end: `ssh -N -L 8000:127.0.0.1:8000 <host>`, then
  `http://127.0.0.1:8000/v1`.
- Run the server without a key, and leave the key unset.

`CHATGPT_AUTH_URL`, which replaces OpenAI's authorization server for the sign-in in
Agentty and for `ag-harness login chatgpt`, follows the same rule.

A plain `http` loopback address, of a model server or in `CHATGPT_AUTH_URL`, is reached
directly when a proxy is configured, such as with `HTTP_PROXY`; every other request
follows the proxy settings of the environment.

Provider notes:

- Kimi: the default is Moonshot AI's international endpoint; set `KIMI_BASE_URL` to
  `https://api.moonshot.cn/v1` for the mainland platform.
- Z.ai: recorded costs assume the international list prices; the mainland platform,
  `https://open.bigmodel.cn/api/paas/v4`, has its own accounts and prices.
- MiniMax: served through its Anthropic-compatible API.
- Tencent TokenHub: recorded costs assume the international list prices, and keys from
  its Guangzhou site do not work on the international one.
- Gemini: costs assume the Standard paid tier's prices, and a Google AI Studio key
  works. A model Antigravity also serves runs through the Gemini API on `ag-harness` and
  through the `agy` CLI on Antigravity, as the agent you picked it under.

Every reasoning level in `/reasoning` works on these models: a provider that accepts
fewer efforts receives the nearest one it supports. GLM takes `low`, `high`, and `max`,
so `medium` is sent as `high` and `xhigh` as `max`; Tencent takes `low`, `medium`, and
`high`, so `xhigh` and `max` are sent as `high`; MiniMax takes all five. Gemini 4 Neon
takes up to `xhigh`, so `max` is sent as `xhigh`, and Gemini 4 Carbon up to `high`, so
`xhigh` and `max` are sent as `high`.

### OpenAI Models

<a id="backends-harness-openai"></a> The OpenAI models run through OpenAI's Responses
API with a paid OpenAI Platform API key: choose a `gpt-*` model under `ag-harness` in
`/model` and paste the key, or export `OPENAI_API_KEY` before the first launch to import
it.

- Usage is billed to the key's organization. To use a ChatGPT subscription instead, pick
  a `chatgpt/` model
  ([ChatGPT Plan Models](@/docs/agents/harness.md#backends-harness-chatgpt)) or run a
  **Codex** session.
- `OPENAI_BASE_URL` selects another Responses API endpoint.
- Each request resends the session history, billed at OpenAI's cached-input rate where
  cached. Prompts over 272,000 input tokens cost twice the input rate, which long
  sessions can reach.

### ChatGPT Plan Models

<a id="backends-harness-chatgpt"></a> Models with a `chatgpt/` prefix use the same
Responses API billed to your ChatGPT plan instead of API credits. Sign in once; the
harness stores and refreshes the sign-in in `~/.agentty/auth/chatgpt.json` (or
`$AGENTTY_ROOT/auth/chatgpt.json`, or `CHATGPT_AUTH_FILE`):

```sh
ag-harness login chatgpt
agentty   # then choose a chatgpt/ model under ag-harness in /model
```

- Usage counts against your plan's limits.
- Pressing `Enter` on such a row, or sending a prompt on a signed-out `chatgpt/` model,
  opens a sign-in popup that opens your browser and then switches the session to the
  model.
- A `chatgpt/` model always uses the plan and a bare `gpt-*` model always uses the
  stored OpenAI API key; neither falls back to the other.

### Claude Models

<a id="backends-harness-claude"></a> The Claude models run through Anthropic's Messages
API with a Claude Console API key: choose a `claude-*` model under `ag-harness` in
`/model` and paste the key, or export `ANTHROPIC_API_KEY` before the first launch to
import it.

- Usage is billed to the key's Console organization at API rates, never to a Claude
  subscription.
- `ag-harness` and the **claude** agent share these model names and descriptions but not
  their backend: `ag-harness` rows, badged `[paid]`, always use the stored Anthropic API
  key, and `claude` rows always use the `claude` CLI; neither falls back to the other.
  Settings and the status bar show them as `claude/<model>` and `harness/<model>`, and
  harness rows in Settings add their price class, such as `harness/<model> · cheap`.
- `ANTHROPIC_BASE_URL` also accepts the origin alone, such as
  `https://api.anthropic.com`, as Anthropic's SDKs and Claude Code read it.
- Each request resends the session history, billed at Anthropic's cache-read rate where
  cached. A Claude Haiku request whose prompt exceeds 100,000 tokens, cached tokens
  included, costs five times its listed rates, which long sessions can reach; reported
  costs include it.
- When fitting a long session to the context window rewrites earlier turns, Anthropic
  may refuse the reasoning recorded after them: always for Claude Fable, and for the 5.5
  models only on API keys of organizations created on or after August 31, 2026. The
  harness then has the API drop that reasoning, re-sending a refused 5.5 request once,
  and the model continues without it; older organizations keep it on the 5.5 models.
- `ANTHROPIC_` variables and `CLAUDE_CODE_OAUTH_TOKEN` are removed from the `bash`
  environment.

### Local and Self-Hosted Models

<a id="backends-harness-local"></a> Agentty lists the models served by an
OpenAI-compatible Chat Completions endpoint, by default Ollama, so a running Ollama
needs no configuration. Other servers, such as llama.cpp `llama-server`, LM Studio, or
vLLM, are listed through their models endpoint.

```sh
OLLAMA_CONTEXT_LENGTH=32768 ollama serve   # or raise the Ollama app's context length
agentty
```

| Variable                              | Default                     | Meaning                                    |
| ------------------------------------- | --------------------------- | ------------------------------------------ |
| `OPENAI_COMPATIBLE_BASE_URL`          | `http://127.0.0.1:11434/v1` | Endpoint including `/v1`; Ollama's default |
| `OPENAI_COMPATIBLE_API_KEY`           | None                        | Bearer token, such as vLLM's `--api-key`   |
| `OPENAI_COMPATIBLE_MODEL`             | None                        | Model to list when the server lists none   |
| `OPENAI_COMPATIBLE_CONTEXT_WINDOW`    | Reported, else `32768`      | Tokens the server runs the model with      |
| `OPENAI_COMPATIBLE_MAX_OUTPUT_TOKENS` | A quarter of the window     | Tokens reserved for each response, ≤ 8192  |
| `OPENAI_COMPATIBLE_REPORTED_COST`     | `1`                         | `0` ignores the cost the endpoint reports  |

- The model must support tool calls. Typical base URLs are `http://127.0.0.1:8080/v1`
  for `llama-server`, `http://127.0.0.1:1234/v1` for LM Studio, and
  `http://127.0.0.1:8000/v1` for vLLM. The URL takes no user name, password, query, or
  fragment: set `OPENAI_COMPATIBLE_API_KEY` instead. With any of them, or without
  `http://` or `https://`, the picker lists no models from the server and turns fail. A
  server on another machine that needs a key follows
  [the rule for endpoints](@/docs/agents/harness.md#backends-harness-base-urls). When
  reading the server's models or context window fails, the error names the server by its
  scheme, host, and port.
- Ollama loads models with a 4,096-token window unless `OLLAMA_CONTEXT_LENGTH` or the
  app setting raises it, and silently drops the start of longer requests. Agentty reads
  the window an Ollama model runs with before each turn, fits requests to it, and stops
  the turn below 16,384 tokens, asking you to raise the window. The picker shows a
  loaded model's running window, as in `runs 4k ctx, needs 16k`, or otherwise its
  maximum, as in `up to 40k ctx`.
- Other servers, and hosted gateways such as OpenRouter, state the window in their
  models listing (`context_length`, `context_window`, `max_model_len`, and similar
  fields). Agentty reads it before each turn, with the largest response the server
  writes, and the picker shows it as `runs 1M ctx`. A listing that cannot be read never
  fails the turn: Agentty reuses the window the server last reported while it runs. A
  listed window below 16,384 tokens stops the turn unless you set the window yourself.
- For servers that report no window, Agentty assumes 32,768 tokens and the picker says
  so, as in `assumes 32k ctx`. Set `OPENAI_COMPATIBLE_CONTEXT_WINDOW` to the window the
  server actually uses; the picker then shows `set to 40k ctx`. A set window replaces
  one a listing says the model supports, and is capped by a window the server enforces:
  the one Ollama has loaded, vLLM's `max_model_len`, or a listed
  `loaded_context_length`. Agentty budgets input for these models with a 50% margin.
- These models have no list price, so their usage shows tokens without a cost unless the
  endpoint reports what it charged: a gateway such as OpenRouter sends each response's
  cost as `usage.cost`, and Agentty shows that amount, taking it to be US dollars.
  Agentty reads it only from the endpoint you configure in `OPENAI_COMPATIBLE_BASE_URL`,
  never from another provider. A response the gateway billed to your own provider key
  (`is_byok`) shows no cost, because the gateway's figure leaves out what the provider
  charges you directly. For a gateway that reports credits or another currency, set
  `OPENAI_COMPATIBLE_REPORTED_COST` to `0` or `false`, and usage shows tokens only; `1`
  or `true` is the default, and any other value fails the turn.
- The reasoning level is not sent; the model uses its server default.
- Reasoning models that write `<think>` blocks into their reply, such as DeepSeek-R1,
  work as-is: Agentty drops the reasoning and accepts a plain-text reply as the answer.

## API Keys and Readiness

<a id="backends-harness-api-keys"></a> Harness API keys live in
`~/.agentty/auth/api_keys.json` (or `$AGENTTY_ROOT/auth/api_keys.json`), readable only
by you. Pressing `Enter` on a hosted `/model` row whose provider has no stored key opens
a popup where you paste the key; Agentty saves it and switches the session to the model.
A key exported in the table's variable is copied into the file the first time Agentty
finds none stored for that provider; after that the file wins and the variable is
ignored. To replace a key, edit its entry in the file, or remove the entry and select
that provider's model in `/model` to paste a new key.

`/model` lists every hosted model, but one runs only once its key, sign-in, or local
server is available: a model without its key asks for it, and a `chatgpt/` model offers
its sign-in. While an agent CLI is installed, new sessions keep starting on the
configured CLI model. Without one, Agentty starts only when a harness model is ready or
you picked a local model earlier, and new sessions start on it; a model that still needs
a key or sign-in is never chosen as the default.

## Choosing a Model

<a id="backends-harness-model"></a> Choosing `ag-harness` in `/model` lists every
harness model: local models first, marked `[local]` with their context window and
server, then hosted models marked `[paid]` with the same descriptions as the other
agents' models, with OpenAI, Claude, DeepSeek, Z.ai, MiniMax, Tencent, and Gemini models
last, in that order. A new session starts on a DeepSeek, Z.ai, MiniMax, Tencent, or
Gemini model only when no other harness model is ready:

```text
[local] qwen3:latest              runs 32k ctx · Ollama
[local] gemma:latest              no tool calls · Ollama
[paid] <model>                    <description>
```

Switching a session between `ag-harness` and a CLI agent keeps the conversation: the
next turn replays the session transcript to the new agent. A session can also switch
harness models between turns. A model from another provider sees earlier reasoning as
short notes of at most 1 KiB each, and switching back restores it.

Price classes follow each provider's list price per million output tokens: `cheap` is at
most $2.50, `premium` at least $15, and `standard` in between. The
[cheap models](@/docs/agents/backends.md#harness-models) suit simple work such as titles
and commit messages. Meta may train on prompts and completions sent to the Muse
contributor model.

Pressing `Enter` on a row that needs an API key or sign-in opens a popup to provide it.
On a row that cannot run a turn otherwise, such as a model without tool calls or a
provider without its base URL, it keeps the current model and shows what is missing,
such as `` `<model>` needs `DASHSCOPE_BASE_URL` ``. The list refreshes each time you
open it, so newly pulled models and started servers appear without a restart.

The harness model you pick never changes the project default model. It becomes the model
new sessions start on when no backend CLI is installed. Until you pick one, those
sessions prefer a ready local model, then the first ready paid model in list order. An
imported API key, such as `OPENAI_API_KEY` or `ANTHROPIC_API_KEY` set for other tools,
therefore never displaces a ready local model or a provider listed before it; when
nothing else is ready, its provider's first model becomes the default. A remembered
local model stays the default while its server is stopped; a remembered paid model whose
key is gone gives way to the next ready model.

<a id="backends-harness-fast-model"></a> **Settings → Default Fast Model** also lists
every ready harness model with its price class, such as `harness/<model> · cheap`, to
run commit messages and titles for every session type, and to summarize long sessions
when it has structured output; Qwen, Kimi, and local models have none. Agentty never
picks a harness model for this itself; while the chosen model is not ready, the Fast
default falls back as if unset. **Settings → Default Review Model** lists the same ready
harness models to run focused reviews; while the chosen one is not ready, reviews use
the Default Smart Model. Commit messages, titles, and focused reviews use the project's
default models when their agent CLI is installed, otherwise the session's harness model.

## Sandbox

- Inspection turns can read the worktree. Chat turns can also write files and run
  `bash`. Provider keys and endpoints are removed from the `bash` environment.
- <a id="backends-harness-sandbox"></a> `bash` runs in the operating system's sandbox
  where it is available: Seatbelt on macOS, Bubblewrap on Linux. Commands can read the
  disk but write only the session worktree's files and the session's own temporary
  directory. Credential stores such as `~/.ssh`, `~/.aws`, `~/.config/gh`, the
  keychains, and browser profiles stay hidden, and so do Agentty's database, pasted
  images, harness history, stored API keys, and ChatGPT sign-in. Agentty shows a
  `[Sandbox]` hint when a command may have been blocked, and never reruns one outside
  the sandbox on its own. Commands inside the sandbox have `AGENTTY_SANDBOX=1` in their
  environment, so a project's checks can skip what cannot pass there; commands that run
  without the sandbox do not.
- <a id="backends-harness-outside-sandbox"></a> When a command needs to run outside the
  sandbox, such as one that uses the Podman machine, the agent asks with a reason. At
  the end of the turn the session asks **Run outside the sandbox?** as a question,
  showing the exact command and the reason. Choose **Run it outside the sandbox** to
  allow it once in the next turn, **Always run this command outside the sandbox in this
  session** to allow that exact command for the rest of the session, or **Keep it in the
  sandbox**. An allowed command runs with your full access and a minimal environment,
  without the session's temporary directory. Agentty shows only commands of printable
  ASCII characters, so what you approve is exactly what runs. Questions from graph nodes
  and task agents never offer this.
- Commands keep network access, including to services listening on `localhost` such as
  local databases or a Docker TCP socket, but cannot reach Unix sockets: not Docker's,
  and not the SSH agent's, so Git over SSH with agent keys fails inside a session.
  Agentty pushes outside the sandbox itself. The Podman machine's SSH keys and container
  registry credentials are hidden too, so `podman` cannot reach its machine from a
  session.
- Environment variables that look like credentials (names containing `TOKEN`, `SECRET`,
  `PASSWORD`, or `CREDENTIAL`, ending in `_KEY`, connection strings such as
  `DATABASE_URL`, the OpenTelemetry exporter's `OTEL_EXPORTER_OTLP_HEADERS` and its
  per-signal forms such as `OTEL_EXPORTER_OTLP_TRACES_HEADERS`, and every `AWS_`, `GH_`,
  `GITHUB_`, and `GITLAB_` variable) never reach commands, besides the model providers'
  keys. The GitHub CLI is therefore unauthenticated inside a session.
- Git metadata is read-only: commands can run `git status`, `git diff`, and `git log`,
  but `git add`, `git commit`, `git stash`, and creating or switching branches fail.
  Agentty commits the session's changes itself after each turn, so nothing is lost. A
  repository a command creates elsewhere, such as with `git init` in the temporary
  directory, is its own and works normally. Agentty's own Git ignores replacement refs
  and grafts. Where commands run without the sandbox and the session's base branch moves
  or disappears during a turn, Agentty commits and publishes nothing and says how to
  restore it. A session turn still keeps its answer and questions, and its changes are
  committed after the next turn; a task or graph node fails. No turn starts while the
  base does not resolve.
- The temporary directory, `~/.agentty/harness/<session>/tmp/`, holds the Cargo
  (`CARGO_HOME`), npm, Go, pip, and `XDG_CACHE_HOME` caches of that session only, and is
  removed with the session; host tools and other sessions never read it. Commands can
  change anything inside it, but cannot move or remove the directory itself.
- Commands cannot install toolchains or tools into the home directory: `rustup`
  toolchain installs (including those a `rust-toolchain.toml` triggers), `go install`
  into `~/go/bin`, and Gradle, Maven, or pnpm homes in `~/.gradle`, `~/.m2`, or the pnpm
  store fail. Install them in a terminal outside the session, then run the session's
  commands again.
- Where the sandbox cannot run, commands run without it, and the session shows a
  `[Sandbox Warning]` as soon as the turn starts, naming what is missing and how to fix
  it. It appears once, and again when the reason changes or after the sandbox worked in
  between, which a `[Sandbox]` note confirms. On Linux, install Bubblewrap (for example
  `sudo apt install bubblewrap`), allow unprivileged user namespaces, and run kernel 6.2
  or later; on macOS, start Agentty outside other sandboxes. Restart Agentty after
  upgrading it, since the running process uses its own executable as the sandbox helper.
  Sync conflict assistance and execution-graph task turns in a session warn the same
  way. Merge conflict assistance, commit assistance, and other utility prompts never run
  commands without the sandbox: where it cannot run they fail with the same fix.

## Caches

- <a id="backends-harness-cargo-cache"></a> Rust projects keep a Cargo download cache in
  `~/.agentty/cache/cargo/`, one per project. When a session's worktree has a
  `Cargo.lock` naming crates.io packages the cache lacks, Agentty fetches them outside
  the sandbox in the background, when the session starts and before each turn, and shows
  a short note in the session. The fetch reads only the lockfile's crates.io entries,
  never the worktree's manifest, so Git dependencies, path dependencies, and other
  registries a session names are never fetched. It also reads none of your Cargo
  configuration or credentials: it runs your default toolchain's `cargo` in a fresh
  directory under `XDG_RUNTIME_DIR` or `TMPDIR`, used only when no other user can write
  above it (a shared `/tmp` does not qualify, so without such a directory Agentty does
  not cache), with its own empty Cargo home, passing on only `PATH`, `HOME`, the
  `rustup` settings, and proxy and certificate variables, and it keeps only archives
  from crates.io itself. If your network reaches crates.io only through a mirror, the
  fetch fails quietly and sessions keep downloading per session. From the next turn,
  Agentty copies the cached archives the session's lockfile names into its own
  `CARGO_HOME`, each checked against the lockfile's checksum, so locked builds download
  only what the cache misses. Sandboxed commands cannot read or write the cache, and
  what one session changes in its own `CARGO_HOME` never reaches another. The cache
  holds the crates.io archives your projects' lockfiles pinned, and Cargo removes those
  no fetch used for three months; delete `~/.agentty/cache/cargo/` to reclaim the space
  at any time. Projects that replace crates.io in their own `.cargo/config.toml`, Git
  dependencies, and other tools' caches are still downloaded per session, and a failed
  fetch only means the session downloads its dependencies itself.
- <a id="backends-harness-host-caches"></a> `Share Host Caches`, a project setting that
  is off by default, makes the next turn of every session in the project use your own
  Cargo registry and Git dependencies, Go module and build caches, pip cache, and npm
  cache instead, so dependencies download once. The setting is per project, but the
  caches are not: a session in this project could plant code that later runs in the
  builds of all your other projects and of your own terminal. Leave it off unless you
  trust every session in this project with that.
- Cargo's programs, configuration, and credentials stay out of reach, and sessions do
  not clean the shared Cargo cache. Agentty creates Cargo's cache directories when they
  are missing; Go, pip, and npm caches that do not exist yet stay per session. A cache
  that is a link, lies outside your home directory, in its `Library`, or on `PATH`,
  overlaps the worktree or another shared cache, or has a hard-linked lock file also
  stays per session, and the session says which. On macOS that includes the default Go
  build and pip caches under `~/Library/Caches`; point `GOCACHE` or `PIP_CACHE_DIR`
  elsewhere in your home directory to share them. Commands can change what is inside a
  shared cache, but cannot move or remove the cache directory itself. One-shot utility
  prompts, such as titles and commit messages, never share caches; sync conflict
  assistance runs in the session and does. Turning the setting off returns later turns
  to the session's own caches.
- While the setting shares your Cargo caches, it takes the place of the project's
  [Cargo cache](#backends-harness-cargo-cache): your own registry already keeps every
  download, so nothing is copied in. When your Cargo caches cannot be shared, sessions
  use the project's Cargo cache, as with the setting off.
- Your Cargo configuration still applies: Cargo finds `~/.cargo/config.toml` above a
  worktree in the home directory, and otherwise Agentty links your `CARGO_HOME`'s
  configuration into the sandbox before each turn, replacing whatever configuration or
  credential files commands left there. Other settings kept in `~/.cargo` do not reach
  sandboxed commands.

## Turns and Output

- Messages and reasoning stream into the session's live timeline in the order the model
  makes them, and its tool calls are counted below them, with a `Preparing a tool call`
  row while tool arguments arrive; each call row shows what the call acted on: a path, a
  search query, or a command. A command counts as failed when its own exit status is
  nonzero, including a failing stage before a pipe such as `cargo test | tail -20`, or
  when it runs past its time limit, and so does a rejected edit. Streamed text is
  replaced by the saved answer when the turn ends, and only the saved answer is kept,
  below a summary of the turn's edits, failures and recoveries, and explorations; a
  stopped or failed turn keeps that summary and its error notice.
- Each model response is capped at 32,000 tokens, or 30% of the model's output limit
  when that is larger, and never more than the model's output limit or the context the
  prompt leaves, so a runaway response stops in minutes. `chatgpt/` plan models accept
  no cap, so their responses run uncapped. When a response hits its cap, the harness
  keeps what the model wrote and asks it to finish in smaller pieces, at most twice in a
  row. A tool call cut short never runs; the model is told the response used its whole
  output limit and asked to send the call again with no other tool call beside it, and a
  cut-off `write` is also told to split a large diff. A gateway such as OpenRouter may
  report a response cut off inside a tool call as an ordinary tool call; it is
  recognized as cut off when the provider's own finish reason reports the output limit
  or, without such a reason, the response used its whole cap. If the third response is
  still cut off, the turn ends with the partial answer under an `[Incomplete Answer]`
  notice instead of failing. Commit messages, titles, and other background prompts have
  no notice to show, so they fail instead.
- A clarification question is checked before it is shown: its text must be nonempty and
  at most 2,000 characters, with at most 5 options of 1 to 300 characters each. The
  harness asks the model to correct a question outside these bounds, at most twice, and
  fails the turn if it still is.
- Pasted images are not supported; such prompts fail before reaching the model.
- A content-free report of each turn, also one that failed but not one that was stopped
  while it ran (token usage, context fitting, corrections, and tool activity), is kept
  in the `harness_turn_report` database table, including after the session is deleted.

## Long Sessions

History is stored per session under `~/.agentty/harness/` and removed with the session.

Each request fits within an input budget below the model's context window, leaving out
older turns that no longer fit, including after switching to a smaller model. A turn
whose task needs more than the window holds stops once it mostly re-reads the same
results that had to be removed to fit, reporting that the task does not fit the model's
context window: use a model with a larger window, or raise the window configured for a
local server. A turn that also reaches something new for each result it re-reads is not
stopped.

<a id="backends-harness-compaction"></a> Long sessions also compact automatically: once
earlier turns nearly fill the model's context window, or no longer fit the history the
session replays (at most 256 KiB), the harness summarizes them before the turn and later
turns carry the summary instead. The session view then shows a `[Context]` notice naming
the model that wrote the summary, or a `[Context Warning]` when summarizing failed and
the oldest turns were dropped instead; after a failure the session waits one turn, then
a doubling number up to 32, before summarizing again; switching the session's model ends
the wait, and changing the Default Fast Model does not. These notices are never sent to
models. The summary runs on the
[Default Fast Model](@/docs/agents/harness.md#backends-harness-fast-model) when it is a
ready harness model with structured output, and otherwise on the session's own model.
Its tokens count toward the session's usage, and its report entry is priced at the
summarizing model's prices. Task agents and graph nodes do not compact.
