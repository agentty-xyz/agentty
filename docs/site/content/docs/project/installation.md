+++
title = "Installation and Releases"
description = "Install each Agentty tool: package managers for the released ones, a source build for Sync, Vision, Usage, and Release. How releases are made and verified."
weight = 1
+++

<a id="project-installation"></a> The released tools share one version and are released
together. The others are built from source.

<!-- more -->

## Released Tools

<a id="project-installation-released"></a> Released programs run on 64-bit macOS and
Linux.

| Tool                    | Install                                                                                                 |
| ----------------------- | ------------------------------------------------------------------------------------------------------- |
| Agentty ADE             | [Installation](@/docs/getting-started/installation.md) lists every method                               |
| Agentty Harness command | `brew install agentty-xyz/tap/ag-harness-cli`, or [the installer script](@/docs/harness/cli.md#install) |
| Agentty Harness library | `cargo add ag-harness`                                                                                  |
| Router library          | `cargo add ag-router`                                                                                   |
| Testty command          | `npm install --global @agentty-xyz/testty`, or [another method](@/docs/testty/_index.md#install)        |
| Testty library          | `cargo add --dev testty`                                                                                |

The Homebrew package `ag-harness-cli` installs the `ag-harness` command. Its version on
crates.io is old, so do not install it with Cargo.

The [library](@/docs/harness/library.md) and [router](@/docs/harness/router.md) guides
describe `main` and install the crates from it.

## Tools Without a Release

<a id="project-installation-source"></a> These need a
[Rust toolchain](https://rustup.rs) and, except for Vision and Agentty Release, a
checkout of the repository:

| Tool            | Install                                                                                                  |
| --------------- | -------------------------------------------------------------------------------------------------------- |
| Agentty Sync    | `cargo install --locked --path apps/sync`, then [run it](@/docs/sync/local.md)                           |
| Agentty Vision  | A GitHub Actions step that builds it in the job: [set it up](@/docs/vision/setup.md)                     |
| Agentty Usage   | `cargo install --locked --path apps/ag-usage`, then [report](@/docs/ag-usage/_index.md#report-your-runs) |
| Agentty Release | `cargo install` [from a pinned commit](@/docs/ag-release/_index.md#install)                              |

## How a Release Is Made

<a id="project-releases"></a>

1. A pull request raises the shared version and adds the entry to the
   [changelog](https://github.com/agentty-xyz/agentty/blob/main/CHANGELOG.md).
1. A maintainer tags the merged commit. The release workflow, which
   [Agentty Release](@/docs/ag-release/_index.md) generates, builds and checks every
   program.
1. A maintainer approves the release. The workflow publishes it on
   [GitHub](https://github.com/agentty-xyz/agentty/releases), then on npm, crates.io,
   and Homebrew.

The files of a GitHub release have a build attestation. Check a downloaded file with the
[GitHub CLI](https://cli.github.com/):

```bash
gh attestation verify PATH_TO_FILE --repo agentty-xyz/agentty
```
