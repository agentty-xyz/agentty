<div align="center">

<h1>Agentty</h1>

![NPM Version](https://img.shields.io/npm/v/agentty)
[![codecov](https://codecov.io/gh/agentty-xyz/agentty/graph/badge.svg?token=YRGKGTM0HP)](https://codecov.io/gh/agentty-xyz/agentty)
[![Postsubmit](https://github.com/agentty-xyz/agentty/actions/workflows/postsubmit.yml/badge.svg?branch=main)](https://github.com/agentty-xyz/agentty/actions/workflows/postsubmit.yml)

[![Quality gate status](https://sonarcloud.io/api/project_badges/measure?project=agentty-xyz_agentty&metric=alert_status)](https://sonarcloud.io/summary/new_code?id=agentty-xyz_agentty)
[![Bugs](https://sonarcloud.io/api/project_badges/measure?project=agentty-xyz_agentty&metric=bugs)](https://sonarcloud.io/summary/new_code?id=agentty-xyz_agentty)
[![Code Smells](https://sonarcloud.io/api/project_badges/measure?project=agentty-xyz_agentty&metric=code_smells)](https://sonarcloud.io/summary/new_code?id=agentty-xyz_agentty)
[![Duplicated Lines (%)](https://sonarcloud.io/api/project_badges/measure?project=agentty-xyz_agentty&metric=duplicated_lines_density)](https://sonarcloud.io/summary/new_code?id=agentty-xyz_agentty)
[![Coverage](https://sonarcloud.io/api/project_badges/measure?project=agentty-xyz_agentty&metric=coverage)](https://sonarcloud.io/summary/new_code?id=agentty-xyz_agentty)

Agentty is a set of open-source tools for agentic development, built with Rust. Its
flagship is a terminal ADE (Agentic Development Environment) that runs AI coding agents
in sessions, each on its own Git worktree branch, and shows every session's output and
diff so you can review the changes before you merge them. The tools around it, an agent
harness, a model router, remote control, and a record of the work in a project, work on
their own and compose in your applications.

[Tools](#tools) · [Quick Start](#quick-start) · [Installation](#installation) ·
[Supported CLI Agents](#supported-cli-agents) · [Usage](#usage) ·
[Documentation](#documentation) · [Contributing](#contributing) · [License](#license)

<img src="docs/site/static/demo/demo.gif" alt="Agentty demo" width="900" />

</div>

______________________________________________________________________

## Tools

- **[Agentty](https://agentty.xyz/docs/getting-started/overview/)**: the terminal ADE,
  built with [Ratatui](https://ratatui.rs), with agent sessions on isolated Git
  worktrees, review, merge, and pull requests.
- **[`ag-harness`](crates/ag-harness/README.md)**: a Rust library for LLM agents with
  typed answers, deny-by-default tools, and durable sessions.
- **[`ag-harness` CLI](apps/ag-harness-cli/README.md)**: a terminal chat with a model
  over a repository, with an unstable `serve` protocol for clients.
- **[`ag-router`](crates/ag-router/README.md)**: one Rust API for structured chat, tool
  calls, and embeddings across model providers.
- **[Remote control](https://agentty.xyz/docs/usage/remote-control/)** (preview): follow
  and steer sessions from a browser or phone, encrypted end to end; `ag-remote` is its
  crate.
- **[`ag-relay`](https://agentty.xyz/docs/architecture/remote-control-design/)**: a
  library that joins devices to Agentty instances, for a platform to embed.
- **[Sync](https://agentty.xyz/docs/sync/)**: the record of the work in a project, as
  tasks under milestones that agents take, note, and finish over MCP.
- **[`ag-sync`](apps/ag-sync-server/README.md)**: Sync's self-hosted server binary and
  [core library](crates/ag-sync/README.md), with guides to run it
  [locally](https://agentty.xyz/docs/sync/local/) and on
  [Fly.io](https://agentty.xyz/docs/sync/fly/).
- **[`testty`](apps/testty/README.md)**: a framework for end-to-end tests of terminal
  apps through a real PTY.

Sync has no release yet, so it installs from source, as its guides describe. The
[module map](https://agentty.xyz/docs/architecture/module-map/) lists the other `ag-*`
crates these tools share.

## Quick Start

Agentty needs [Git](https://git-scm.com/) and at least one signed-in
[agent CLI](#supported-cli-agents) on your `PATH`.

```sh
npm install -g agentty
cd path/to/your/repository
agentty
```

In the **Sessions** tab, press `a`, choose `Regular`, type a prompt, and press `Enter`.
The agent works in its own worktree branch; press `d` in the session to review the diff
before you merge it. See the
[installation guide](https://agentty.xyz/docs/getting-started/installation/) for the
full first run.

## Installation

| Method         | Command                                    |
| -------------- | ------------------------------------------ |
| npm            | `npm install -g agentty`                   |
| Bun            | `bun add --global agentty`                 |
| pnpm           | `pnpm add --global agentty`                |
| npx            | `npx agentty` (runs without installing)    |
| Homebrew       | `brew install agentty-xyz/tap/agentty`     |
| Cargo          | `cargo install agentty`                    |
| cargo-binstall | `cargo binstall agentty` (prebuilt binary) |

Or use the shell installer:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/agentty-xyz/agentty/releases/latest/download/agentty-installer.sh | sh
```

- The `npm`, Bun, and `pnpm` packages require Node.js 18 or newer on your `PATH`.
- Every method listed here updates automatically, except `npx`, which fetches the latest
  release on each run.
- Prebuilt Linux binaries need glibc 2.35 or newer; older distributions and musl systems
  such as Alpine get the statically linked musl build.
- `cargo install` on macOS needs Xcode Command Line Tools.

See [Installation](https://agentty.xyz/docs/getting-started/installation/) for update
commands, troubleshooting, and release verification.

## Supported CLI Agents

Install and sign in to at least one agent CLI before starting a session:

| Agent               | Command  | Setup                                                                                                                                    |
| ------------------- | -------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| Codex (recommended) | `codex`  | Install the [Codex CLI](https://github.com/openai/codex) and run `codex login`.                                                          |
| Claude              | `claude` | Install [Claude Code](https://github.com/anthropics/claude-code) and run `claude auth login`.                                            |
| Antigravity         | `agy`    | Install version 1.5.8 or newer of the [Antigravity CLI](https://github.com/google-antigravity/antigravity-cli) and run `agy` to sign in. |

Agentty uses each provider's official non-interactive CLI or app-server surface
(`codex app-server`, `claude -p --input-format stream-json`, or
`agy --input-format stream-json`) after you authenticate with that provider's CLI. It
does not implement OAuth flows, read provider OAuth tokens directly, or call private
provider APIs.

> [!WARNING]
>
> You are responsible for choosing an authentication method that is permitted for your
> account, plan, and usage pattern.
>
> - **Codex** supports ChatGPT sign-in for subscription-backed usage, subject to the
>   [OpenAI Terms of Use](https://openai.com/policies/terms-of-use/).
> - **Claude**: use API key authentication through Claude Console or a supported cloud
>   provider instead of a Claude Free, Pro, or Max subscription sign-in; see Anthropic's
>   [legal and compliance docs](https://code.claude.com/docs/en/legal-and-compliance).
> - **Antigravity**: prefer authentication backed by a Google Cloud project or an API
>   key over a Google Account subscription sign-in; the
>   [Antigravity terms](https://antigravity.google/terms) do not yet say how
>   subscription access applies to headless use by third-party tools.
>
> See
> [Authentication and Usage](https://agentty.xyz/docs/agents/backends/#authentication-and-usage)
> for details.

## Usage

Launch Agentty from the repository you want to work in:

```sh
agentty                      # Launch with auto-update enabled (default)
agentty --no-update          # Launch without automatic updates
agentty self update          # Update to the latest release without the terminal UI
agentty --disable-telemetry  # Launch without PostHog usage telemetry
agentty --otlp-endpoint http://localhost:4318/v1/traces  # Export session traces
agentty --help               # Show supported command-line options
agentty --version            # Show the installed Agentty version
```

- **Projects**: add a repository by path (`a`) or scan a folder (`d`) in the
  **Projects** tab. See [Workflow](https://agentty.xyz/docs/usage/workflow/) and
  [Keybindings](https://agentty.xyz/docs/usage/keybindings/).
- **Instances**: only one Agentty instance can use an Agentty root at a time; separate
  `AGENTTY_ROOT` directories run independently.
- **Graphs**: `/graph` requests an execution-graph proposal you can inspect, revise, and
  approve before any node runs. See the
  [workflow guide](https://agentty.xyz/docs/usage/workflow/).
- **Node branches**: a graph node that works in a worktree of its own can have its
  branch pushed and a draft pull request or merge request opened for it on GitHub or
  GitLab, once you answer a question about it. See the
  [workflow guide](https://agentty.xyz/docs/usage/workflow/#usage-node-publishing).
- **Harness**: `/model` also lists `ag-harness`, Agentty's built-in agent loop for local
  and hosted models. See
  [Harness agent](https://agentty.xyz/docs/agents/backends/#backends-harness).
- **Headless runs**: `agentty run --project <path> --model <id> --prompt <text>` runs
  one session without the terminal UI. See
  [Headless Runs](https://agentty.xyz/docs/usage/headless-runs/).
- **Remote control** (preview): follow and steer sessions from a phone or browser
  through the `Platform` tab, or sign in and out without the terminal UI with
  `agentty auth login` and `agentty auth logout`. See
  [Remote Control](https://agentty.xyz/docs/usage/remote-control/) and
  [Agentty Platform](https://agentty.xyz/docs/usage/platform/).
- **Telemetry**: release builds send usage events to the Agentty PostHog project unless
  you pass `--disable-telemetry`. OTLP export is off unless you pass `--otlp-endpoint`,
  and sends data only to your own collector. See
  [Telemetry](https://agentty.xyz/docs/usage/workflow/#telemetry).

## Documentation

The full documentation is at [agentty.xyz/docs](https://agentty.xyz/docs/):

- [Getting started](https://agentty.xyz/docs/getting-started/): installation and
  concepts.
- [Usage](https://agentty.xyz/docs/usage/): workflow, keybindings, headless runs, and
  remote control.
- [Agents & Models](https://agentty.xyz/docs/agents/backends/): backends, permissions,
  authentication, and models.
- [Sync](https://agentty.xyz/docs/sync/): the model, tools, stores, and configuration,
  with guides to running it locally and on Fly.io.
- [Architecture](https://agentty.xyz/docs/architecture/) and
  [core components](https://agentty.xyz/docs/core-components/), including the
  programmatic session API's
  [tasks](https://agentty.xyz/docs/core-components/durable-components/task/) and
  [execution graphs](https://agentty.xyz/docs/core-components/durable-components/execution-graph/).

> [!WARNING]
>
> Agentty is in active development. Releases follow Semantic Versioning, but the current
> `0.y.z` series may still introduce breaking changes. Always review and verify the
> changes Agentty proposes or applies in your repositories before you rely on them.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for contribution guidance.

## License

[Apache-2.0](LICENSE)
