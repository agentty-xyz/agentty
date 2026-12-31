+++
title = "Agentty Release"
description = "ag-release plans, builds, and packages GitHub releases of the binaries in a Cargo workspace, and generates the workflow that runs them. Set up a first plan."
weight = 8
sort_by = "weight"
template = "docs-page.html"
[extra]
overview = true
+++

<a id="ag-release-overview"></a> `ag-release` plans and packages GitHub releases of the
binaries in a Cargo workspace, for any project hosted on GitHub. It reads its settings
from `Cargo.toml` and generates the GitHub Actions workflow that builds and publishes a
release when you push a version tag.

<!-- more -->

## Install

<a id="ag-release-install"></a> `ag-release` has no release of its own. Install it from
a commit you choose, with a [Rust toolchain](https://rustup.rs), and replace `<commit>`
with the full hash:

```bash
cargo install --locked --git https://github.com/agentty-xyz/agentty --rev <commit> ag-release
```

Keep the commit pinned: settings and artifacts can change between commits.

## Quick Start

<a id="ag-release-quick-start"></a>

1. Set `repository = "https://github.com/<owner>/<name>"` on each package you release.
1. Add the settings to the `Cargo.toml` at the workspace root. This example releases the
   package `my-app` for two platforms, with a shell installer:
   ```toml
   [workspace.metadata.release]
   installers = ["shell"]

   [workspace.metadata.release.targets]
   aarch64-apple-darwin = "macos-latest"
   x86_64-unknown-linux-gnu = "ubuntu-22.04"

   [workspace.metadata.release.apps.my-app]

   [workspace.metadata.release.workflow]
   tool = { git = "https://github.com/agentty-xyz/agentty", rev = "<commit>" }
   ```
1. Check the settings and see what a release would hold:
   ```bash
   ag-release plan
   ```
1. Write `.github/workflows/release.yml`, and commit it:
   ```bash
   ag-release workflow
   ```

For each release, run `ag-release prepare <version> --date <YYYY-MM-DD>`, commit the
result with your changelog entry, and push a `v<version>` tag of that commit once it is
on your main branch.

## Configuration

<a id="ag-release-configuration"></a>

| Table under `workspace.metadata.release` | What it sets                                                                        |
| ---------------------------------------- | ----------------------------------------------------------------------------------- |
| The table itself                         | The Cargo profile, the installers, the Homebrew tap, and extra files for archives   |
| `targets`                                | Each target triple and the runner that builds it: 64-bit macOS and Linux            |
| `apps`                                   | The packages to release, with their npm scope and installers; they share a version  |
| `workflow`                               | The pinned `ag-release`, the approval environment, install tests, and your own jobs |

## What It Builds

<a id="ag-release-artifacts"></a>

- An archive for each app and target, with its SHA-256 checksum. The same inputs give
  the same bytes.
- The installers you choose for each app: a shell script, a Homebrew formula, and an npm
  package. `binstall` checks that `cargo binstall` finds the archives.
- A source archive, a checksum list, a manifest of the release, and release notes from
  `CHANGELOG.md`.

The workflow attests the files and publishes the GitHub release. Pushing to a Homebrew
tap, npm, or crates.io is a job you add.

## Read More

The
[package document](https://github.com/agentty-xyz/agentty/blob/main/apps/ag-release/README.md)
is the full reference: every key, command, artifact, and limitation.
