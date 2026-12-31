+++
title = "Agents & Models"
description = "Supported agent backends, available models, and how to configure them."
weight = 1
+++

<a id="backends-introduction"></a> Agentty delegates coding work to AI agents running in
session worktrees: external agent CLIs, or the built-in `ag-harness` agent.

<!-- more -->

## Supported Backends

<a id="backends-supported-backends"></a> The CLI backends are Codex (`codex`,
recommended; supports subscription usage), Claude (`claude`), and Antigravity (`agy`
1.5.8 or newer). Each CLI must be on your `PATH`; install and sign-in steps are in
[Prepare an Agent Backend](@/docs/getting-started/installation.md#prepare-an-agent-backend).
Agentty fails at startup with an install hint when it finds no CLI and no harness model
can start; see [Harness Agent](@/docs/agents/harness-agent.md#backends-harness).

All CLI backends run their turns non-interactively inside the session worktree and
accept pasted prompt images. Claude and Codex accept chat sent into a running turn;
other backends read queued chat on their next turn. See
[Active Turns](@/docs/usage/workflow.md#active-turns-and-the-message-queue).

Agentty uses each provider's official non-interactive CLI or app-server surface
(`claude -p --input-format stream-json`, `agy --input-format stream-json`, or
`codex app-server`) after you authenticate with that provider's CLI. It does not
implement OAuth flows, read provider OAuth tokens directly, or call private provider
APIs. You are responsible for choosing an authentication method permitted for your
account, plan, and usage pattern.

### Permissions

- **Chat turns**: Codex and Claude run commands with full access, outside the provider
  sandbox, so browser tests, local services, PTY tools, container runtimes, and tool
  caches work. Commands are therefore not confined to the session worktree; review the
  diff.
- **Inspection work**: Agentty runs reviews, planning, titles, and read-only graph nodes
  without write access. Codex denies filesystem writes and permission escalation but
  allows shell network requests. Claude runs without a shell, using `Read`, `Glob`,
  `Grep`, `WebSearch`, and `WebFetch`. Antigravity denies shell commands and file
  writes.
- **Automatic orchestrator turns**: a turn Agentty starts on graph events, without the
  user, runs read-only and keeps its own tools off the web and the network. A protocol
  repair of the turn runs in the same mode.
  - Codex runs it with web search disabled and without shell network access. When the
    offline process starts, Agentty reads `codex mcp list --json` and
    `codex features list` for the session folder, and starts the process with every
    listed MCP server switched off by name and every feature that is on switched off,
    including ChatGPT apps, browser and computer use, and plugins, except `fast_mode`
    and `ultrafast_mode`, which only choose a service tier. A feature Agentty does not
    know is switched off too. When either list cannot be read, the turn does not start
    and the chat says why. The lists are read once per offline process. Not confirmed:
    which features a Codex thread needs to answer at all, so a Codex version that needs
    one may fail offline turns, which then stop at the cap.
  - Claude runs it with only `Read`, `Glob`, and `Grep`, and no MCP server. Hooks in the
    user's Claude settings still run. Where a managed MCP configuration makes Claude
    refuse to start without its servers, the turn fails at startup with Claude's reason
    in the chat and stays counted, so such turns stop at the cap; the mode is never
    relaxed to start one.
  - Antigravity denies its commands, file writes, URL reads, page visits, downloads, and
    MCP tools.
  - The in-process harness gives it only the `read` tool, the one tool of its own that
    any read-only turn gets.
  - On every backend the turn's model requests still reach the provider, and the nodes
    of the graphs it directs run with their own permissions, network included.
- Claude turns can always use `WebSearch` and `WebFetch` without a permission prompt,
  and Claude's file-edit tool cannot edit the main checkout. Treat fetched web content
  as untrusted, keep web-backed prompts specific, and review the diff before merging.
- Codex and Claude load the MCP servers configured for their CLI, including plugin
  servers and Claude.ai connectors. MCP tools follow the provider's own approval rules.
- While a project uses a platform's Sync, Agentty adds an MCP server named
  `agentty-sync` to the chat and task-agent turns of its sessions, and to graph-node
  turns that run as task conversations, on every backend. Turns that may edit get all
  its tools, read-only turns only its read-only tools, and automatic orchestrator turns
  none. See
  [Sync tools for your agent](@/docs/usage/platform.md#usage-platform-sync-tools).
- Agentty instructs agents to keep project edits inside the worktree. When permissions
  allow writes, build, test, and recording commands may still use external caches,
  temporary files, and container storage.

## Authentication and Usage

### Codex

<a id="backends-codex-authentication"></a> Codex supports signing in with ChatGPT
through `codex login` for subscription-backed usage, and Agentty uses the supported
`codex app-server` surface. Usage remains subject to the
[OpenAI Terms of Use](https://openai.com/policies/terms-of-use/). Other tools take the
same route: OpenClaw documents ChatGPT sign-in for its
[Codex harness](https://docs.openclaw.ai/plugins/codex-harness), and opencode documents
using a ChatGPT Plus or Pro plan with its
[OpenAI provider](https://opencode.ai/docs/providers/#chatgpt).

### Claude

<a id="backends-claude-authentication"></a> For Agentty usage through `claude -p`, use
API-key authentication through Claude Console or a supported cloud provider instead of a
Claude Free, Pro, or Max subscription sign-in. Anthropic's
[Claude Code legal and compliance documentation](https://code.claude.com/docs/en/legal-and-compliance)
describes subscription OAuth as intended for Claude Code and native Anthropic
applications, while developer integrations should use API keys or supported cloud
providers.

If Claude turns or utility prompts fail with `authentication_error`,
`Failed to authenticate`, or `OAuth token has expired`, refresh the CLI session and
retry:

```bash
claude auth login
claude auth status
```

### Antigravity

<a id="backends-antigravity-authentication"></a> For Agentty usage through `agy`
headless mode, prefer authentication backed by a Google Cloud project or API key over a
Google Account subscription sign-in. The
[Antigravity terms](https://antigravity.google/terms) do not currently explain how
subscription access applies when third-party tools invoke headless sessions.

Older `agy` versions are excluded from provider selection; if a session hits one, run
`agy update`. Antigravity keeps conversation context between turns and after a restart.

<a id="backends-gemini-cli-sessions"></a> Sessions and project defaults saved with the
Gemini backend run on Antigravity with the same `gemini-*` models, starting a fresh
conversation on their next turn. Install and authenticate `agy` (see
[Prepare an Agent Backend](@/docs/getting-started/installation.md#prepare-an-agent-backend))
to use them.

## Project Instruction Files

<a id="backends-project-instruction-files"></a> Agentty relies on each backend's native
project-instruction discovery: Codex loads `AGENTS.md`, Claude Code loads `CLAUDE.md`,
and Antigravity loads `AGENTS.md` and `GEMINI.md`. Symlink `CLAUDE.md` and `GEMINI.md`
to a canonical `AGENTS.md` to give every backend the same guidance.

The `ag-harness` agent reads `AGENTS.md`, or `CLAUDE.md` when a folder has no
`AGENTS.md`. When a session starts, it loads the global `AGENTS.md` from Agentty's data
directory (`~/.agentty/AGENTS.md` by default) and the worktree root's file, together cut
to 32 KiB. A file in a subfolder reaches the model the first time the session reads or
writes a file in that folder or below it. Edits made after a session starts reach only
new sessions, except for subfolder files that have not been loaded yet.

## Selecting a Backend

<a id="backends-selecting-a-backend"></a> Use `/model` to choose an installed backend,
or the built-in [harness agent](@/docs/agents/harness-agent.md), then one of its models,
`/reasoning` to change reasoning effort, and `/style` to choose answer length; see
[Slash Commands](@/docs/usage/workflow.md#slash-commands). While a turn runs, model and
speed changes wait for
[queued work](@/docs/usage/workflow.md#active-turns-and-the-message-queue).

<a id="backends-switching-models"></a> `/fast` toggles the session between `Normal` and
`Fast` speed, which reduces latency at higher provider cost. It is supported by
`claude-opus-5-5` and every Codex model except `gpt-5.3-codex-spark`; on other models it
shows an error and keeps the current model. Choosing an incompatible model resets speed
to `Normal`. Antigravity has no speed control. See the provider guides for
[Codex fast mode](https://learn.chatgpt.com/docs/agent-configuration/speed) and
[Claude Code fast mode](https://code.claude.com/docs/en/fast-mode).

The **Projects** tab shows installed CLI versions, and `updating...` while each CLI's
native updater refreshes it at startup. If an Antigravity executable changes while
Agentty is running, wait for discovery or restart before retrying a turn.

<a id="backends-persistent-defaults"></a> In **Settings**, choose a model and reasoning
level for each project role; models that support [fast mode](#backends-switching-models)
also offer `Normal` or `Fast` speed. Other models keep `Normal` speed. Unavailable
backend defaults fall back to an installed backend.

<a id="backends-reasoning-level"></a>

| Role   | Used for                   |
| ------ | -------------------------- |
| Smart  | New sessions               |
| Fast   | Titles and commit messages |
| Review | Focused reviews            |

Session overrides take precedence, and changing defaults does not alter existing
sessions. Session changes do not alter project defaults; change those in
[Settings](@/docs/usage/workflow.md#settings-scope). `Default Response Style` starts new
sessions as `Concise`, the default, `Balanced`, or `Detailed`.

Antigravity maps `xhigh` and `max` reasoning to `high`, except `gemini-4-neon` and
`gemini-4-hydrogen`, which use `xhigh`; `gpt-oss-120b` always uses `medium`, and
`gemini-pro-orchestrator-g1-pro` ignores the level. Claude maps both to `max`, which
`claude-opus-5-5` supports. Codex supports a distinct `max` effort.

## Subagent Limits

Agentty limits each Codex or Claude session to two concurrent subagents, excluding the
parent. Change this with the global `Max Subagents` setting (`1`, `2`, `4`, or `8`) and
restart Agentty to apply it.

Codex limits concurrently open child-agent threads. Claude limits ordinary subagent
spawning, though provider exceptions such as resumed subagents can exceed it.
Enforcement depends on the installed CLI. Antigravity subagents are not capped. These
are per-session provider limits, not host-wide CPU or memory limits.

## Build Job Caps

A [graph](@/docs/usage/graph-proposals.md) node that changes files runs its commands
with parallel build and test work capped at your cores divided by the global
`Graph Writers` setting, and at least one. The caps only ever lower what the environment
you started Agentty with asks for:

- `CARGO_BUILD_JOBS`, `NEXTEST_TEST_THREADS`, `RUST_TEST_THREADS`, and
  `AGENTTY_BUILD_JOBS` get the cap when they are unset or set to a larger whole number.
  A smaller number, and a value that is not a positive whole number, are left as they
  are.
- `MAKEFLAGS` gets `-j` with the cap, keeping its other options and placed before any
  `--`, only when it asks for more jobs than the cap or for unlimited jobs. It is left
  as it is when it asks for fewer jobs or none, when it carries a running `make`
  jobserver, and when it cannot be read with certainty, such as with backslash escapes.

Wrappers of other toolchains can read `AGENTTY_BUILD_JOBS`. An environment variable
overrides a configuration file, so a writer's cap also overrides a smaller job count
pinned in a project's `.cargo/config.toml` or `.config/nextest.toml`. To keep such a
limit, set the variable to it in the environment you start Agentty with, or lower
`Graph Writers` until the cap is no larger.

| Backend     | How commands receive the caps                                              |
| ----------- | -------------------------------------------------------------------------- |
| Harness     | Granted to `bash` in the native sandbox                                    |
| Claude      | Environment of the `claude` process, which its `Bash` tool inherits        |
| Codex       | Environment of `codex app-server`, also set in `shell_environment_policy`  |
| Antigravity | Environment of the `agy` process; not verified to reach sandboxed commands |

Codex applies `shell_environment_policy.include_only` after the values Agentty sets, so
an `include_only` list in your Codex configuration that omits these variables removes
the caps from its commands. The values also appear on the `codex app-server` command
line.

The caps are environment variables, not enforced limits: a command that picks its own
job count, or a tool that reads none of them, is not capped. Only graph writer turns are
capped, not chat turns, one-shot assistance such as commit messages and rebase help, or
the Git commit hooks Agentty runs itself. A writer that is already running keeps the cap
it started with when `Graph Writers` changes.

## Token Usage Reporting

<a id="backends-usage-reporting"></a> Agentty records the tokens each session uses per
model, with the work they served: session turns, titles, commit assistance, focused
reviews, rebase assistance, or other utility prompts. Input counts include prompt-cache
reads and writes, matching the providers' own counts. A detail a backend does not report
is kept as unknown, never as zero, and a turn that reports no counts is recorded as
unreported with no charge. Estimated charges are not bills.

| Backend     | Cache reads | Cache writes | Reasoning     | Context window | Estimated charge                 |
| ----------- | ----------- | ------------ | ------------- | -------------- | -------------------------------- |
| Harness     | Yes         | Anthropic    | Not Anthropic | Yes            | List price of cataloged models   |
| Claude      | Yes         | Yes          | Yes           | Yes            | Claude Code's own, or list price |
| Codex       | Yes         | Yes          | Yes           | Yes            | OpenAI list price, when listed   |
| Antigravity | Yes         | No           | Yes           | No             | None                             |

Claude Code reports each model's tokens and estimated cost, subagents included, as
running totals that a resumed session carries over on Claude Code 2.1.277 and later. A
resumed turn continues the most recent conversation in the session's worktree, which a
chat turn, task agent, or utility prompt may have left. Agentty therefore keeps one set
of totals per session, replaced by every Claude run in the worktree, and charges the
next resumed turn the difference. Runs elsewhere, such as a draft title generated in the
project folder, leave it unchanged. A model without a known price is charged at the
Anthropic list price. When the difference cannot be trusted, the turn falls back to its
main-conversation tokens at the Anthropic list price. This happens on the first resumed
turn after upgrading Agentty, when the Claude Code release is unknown, or when the
previous Claude run reported no totals. While a Claude turn runs, its live figures use
the list price.

A model without a declared cache price has its cached input priced at the input price,
so its estimate is an upper bound.

### Subscription Logins

<a id="backends-subscription-logins"></a> Usage billed to a subscription plan has no
per-token charge, so Agentty shows its API equivalent instead: the same tokens at the
provider's API list prices.

| Backend | Detected when                                        | Priced at                                            |
| ------- | ---------------------------------------------------- | ---------------------------------------------------- |
| Harness | A `chatgpt/` plan model runs.                        | Same-named OpenAI API model, else `unknown`          |
| Claude  | Claude Code uses no API key and Anthropic's own API. | Claude Code's own estimate, or Anthropic list prices |
| Codex   | Codex reports a ChatGPT login.                       | OpenAI list prices                                   |

A Claude run through a bearer token, a gateway, or a cloud provider such as Amazon
Bedrock is charged per token and keeps a plain estimate: Agentty treats a run as metered
when its environment sets `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, or a
`CLAUDE_CODE_USE_*` switch. Claude Code releases that do not name the provider in their
usage cannot be told apart from those, so their runs also keep a plain estimate. While a
Claude turn without an API key runs, its live usage shows tokens without a cost until
its result names the provider. Detection for Claude and Codex is tested against recorded
protocol messages, not live logins.

## Available Models

<a id="backends-available-models"></a> Pickers show only the models below. Stored
project defaults and active sessions that reference a superseded model, such as
`gemini-3.1-pro-preview` or `gemini-3.5-flash-lite`, are upgraded to its replacement;
finished sessions keep their historical model.

### Antigravity Models

- `gemini-4-neon` (default): Gemini 4 Neon model with extra-high reasoning effort.
- `gemini-4-argon`: Gemini 4 Argon model.
- `gemini-4-hydrogen`: Gemini 4 Hydrogen model with extra-high reasoning effort.
- `gemini-pro-orchestrator-g1-pro`: Orchestrator (Argon) model that coordinates
  subagents.
- `gemini-3.8-flash`: Fast Gemini model for agentic and multimodal tasks.
- `claude-opus-5-5` and `claude-sonnet-5-5`: Claude models served through Antigravity.
- `gpt-oss-120b`: Open-weight GPT-OSS 120B model served through Antigravity.

### Claude Models

- `claude-fable-5-2` (default): Claude Fable model for creative, narrative-heavy tasks.
- `claude-opus-5-5`: Latest Claude Opus model for complex agentic tasks.
- `claude-sonnet-5-5`: Balanced Claude model for quality and latency.
- `claude-haiku-5-5`: Fast Claude model for lighter tasks.

### Codex Models

- `gpt-6-astra`: Most capable Codex model for the hardest end-to-end work.
- `gpt-6.1-sol` (default): Near-Astra Codex model for complex work at a lower cost.
- `gpt-6.2-sol`: Latest Codex Sol model for everyday coding work.
- `gpt-6.2-astra`: Most capable GPT-6.2 model for the hardest end-to-end work.
- `gpt-6-luna`: Efficient Codex model for focused, high-volume tasks.
- `gpt-5.3-codex-spark`: Codex spark model for quick coding iterations.

### Harness Models

Listed under [`ag-harness`](@/docs/agents/harness-agent.md#backends-harness) in
`/model`, alongside local models stored as `openai-compatible/<model>`. Models marked
`cheap` have a low [price class](@/docs/agents/harness-agent.md#backends-harness-model):

- Muse: `muse-spark-1.3` and the discounted `muse-spark-1.3-contributor` (`cheap`).
- Kimi: `kimi-k3`.
- Qwen: `qwen3.8-max`, `qwen-plus` (`cheap`), `qwen3.8-flash` (`cheap`), and
  `qwen3.7-flash` (`cheap`).
- ChatGPT plan: `chatgpt/gpt-6.1-sol`, `chatgpt/gpt-6.1-terra`, `chatgpt/gpt-6.2-sol`,
  `chatgpt/gpt-6.2-astra`, `chatgpt/gpt-6-astra`, `chatgpt/gpt-6-sol`, and
  `chatgpt/gpt-6-luna`.
- OpenAI API: `gpt-6.1-sol`, `gpt-6.2-sol`, `gpt-6.2-astra`, `gpt-6-astra`, and
  `gpt-6-luna` (`cheap`).
- Anthropic API: `claude-sonnet-5-5`, `claude-opus-5-5`, `claude-fable-5-2`, and
  `claude-haiku-5-5` (`cheap`).
- DeepSeek: `deepseek-v4-pro` (DeepSeek V4 Pro) and `deepseek-flash` (DeepSeek V4.1
  Flash, `cheap`).
- Z.ai: `glm-5.3` (GLM 5.3) and `glm-5.3-flash` (GLM 5.3 Flash, `cheap`).
- MiniMax: `MiniMax-M3.1-Flash` (MiniMax M3.1 Flash, `cheap`).
- Tencent TokenHub: `hy4-flash` (Hy4 flash, `cheap`).
- Gemini API: `gemini-4-neon` (Gemini 4 Neon) and `gemini-4-carbon` (Gemini 4 Carbon).
