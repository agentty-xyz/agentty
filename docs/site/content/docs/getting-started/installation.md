+++
title = "Installation"
description = "Install Agentty, launch your first session, and review generated changes."
weight = 1
+++

<a id="installation-introduction"></a> Install `agentty`, authenticate an agent backend,
and launch your first session.

<!-- more -->

## Install

<a id="installation-options"></a> Agentty requires [Git](https://git-scm.com/) on your
`PATH`.

{% include "partials/install-methods.html" %}

- If `pnpm` reports a global bin-directory error, run `pnpm setup`, reopen your
  terminal, and retry.
- If package install scripts are blocked, the first launch downloads the binary from
  GitHub Releases, so keep network access available.
- Cargo installs on macOS need Xcode Command Line Tools for native process bindings.
  [`cargo-binstall`](https://github.com/cargo-bins/cargo-binstall) installs the prebuilt
  release binary instead: `cargo binstall agentty`.
- Prebuilt Linux binaries run on glibc 2.35 or newer. On older distributions and on musl
  systems such as Alpine, the installers pick the statically linked musl build.

Every method listed here updates automatically from the running binary, except `npx`,
which Agentty leaves alone because `npx agentty` fetches the latest release on each run;
see [Auto-Update](@/docs/usage/workflow.md#auto-update). Shell installs of `v0.19.5` or
earlier need one manual update first. `agentty self update` runs the same update on
demand; see [Update on Demand](@/docs/usage/workflow.md#update-on-demand). To update
manually, use your original method:

| Method         | Update command                        |
| -------------- | ------------------------------------- |
| npm            | `npm install --global agentty@latest` |
| Bun            | `bun add --global agentty@latest`     |
| pnpm           | `pnpm add --global agentty@latest`    |
| npx            | `npx agentty@latest`                  |
| Homebrew       | `brew upgrade agentty`                |
| Cargo          | `cargo install agentty --locked`      |
| cargo-binstall | `cargo binstall agentty`              |
| Shell          | Rerun the shell installer above.      |

<details id="verify-a-github-release">
<summary>Verify a GitHub Release</summary>

Install the [GitHub CLI](https://cli.github.com/) and download a release artifact. Each
artifact has keyless Sigstore build provenance identifying Agentty's release workflow:

```bash
gh attestation verify PATH_TO_ARTIFACT --repo agentty-xyz/agentty
```

Release immutability also protects the published tag and asset set. Verify a release and
a downloaded asset with:

```bash
gh release verify vX.Y.Z --repo agentty-xyz/agentty
gh release verify-asset vX.Y.Z PATH_TO_ARTIFACT --repo agentty-xyz/agentty
```

</details>

## Prepare an Agent Backend

Install and authenticate at least one supported agent CLI on your `PATH` before
launching Agentty:

- **Codex** (`codex`, recommended; supports subscription usage): install the
  [Codex CLI](https://github.com/openai/codex), then run `codex login`.
- **Claude** (`claude`): install
  [Claude Code](https://github.com/anthropics/claude-code), then run
  `claude auth login`.
- **Antigravity** (`agy` 1.5.8 or newer): install the
  [Antigravity CLI](https://github.com/google-antigravity/antigravity-cli), then run
  `agy` and follow its sign-in flow.

Provider subscription and OAuth rules differ, and not every interactive sign-in suits
third-party invocation. See
[Authentication and Usage](@/docs/agents/backends.md#authentication-and-usage) before
choosing credentials.

## Start a Session

1. Run `agentty` from the Git repository you want to work in. From elsewhere, add a
   repository in the **Projects** tab with `a` and press `Enter` to select it.
1. In the **Sessions** tab, press `a` and choose `Regular`.
1. Type your first prompt and press `Enter`. The agent works in its own worktree branch.

Only one Agentty instance can use an Agentty root at a time. If startup reports another
running instance, close it first; a crash releases the lock automatically, so do not
delete the lock file. Separate `AGENTTY_ROOT` directories run independently.

## Review Changes

<a id="installation-review-changes"></a> In session view, press `d` to inspect the diff
before you merge, publish, or discard the changes.

## Launch Options

<a id="installation-launch-options"></a> Run these from the repository you want to work
in:

```sh
agentty                      # Launch with auto-update enabled (default)
agentty --no-update          # Launch without automatic updates
agentty self update          # Update to the latest release without the terminal UI
agentty --disable-telemetry  # Launch without PostHog usage telemetry
agentty --otlp-endpoint http://localhost:4318/v1/traces  # Export session traces
agentty --help               # Show supported command-line options
agentty --version            # Show the installed Agentty version
```

See [Auto-Update](@/docs/usage/workflow.md#auto-update) and
[Telemetry](@/docs/usage/workflow.md#telemetry) for what each option changes, and
[Headless Runs](@/docs/usage/headless-runs.md) to run one session without the terminal
UI.

## Next Steps

- [Overview](@/docs/getting-started/overview.md) — understand sessions, projects, and
  worktree isolation.
- [Workflow](@/docs/usage/workflow.md) — learn how to create, review, and finish
  sessions.
