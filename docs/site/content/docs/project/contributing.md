+++
title = "Contributing"
description = "How to contribute to Agentty: where to report a bug, how to prepare a pull request, and which guides and checks apply to the code you change."
weight = 4
aliases = [ "/docs/contributing/"]
+++

<a id="contributing-overview"></a> Bug reports, ideas, and pull requests are welcome,
and so is work done with an agent: you stay responsible for its correctness and review.

<!-- more -->

## Report a Bug or an Idea

<a id="contributing-issues"></a> Open an
[issue](https://github.com/agentty-xyz/agentty/issues/new/choose). A suspected
vulnerability never goes in an issue: report it as the
[security policy](https://github.com/agentty-xyz/agentty/blob/main/SECURITY.md) says.

## Prepare a Change

<a id="contributing-change"></a>

1. Read
   [`CONTRIBUTING.md`](https://github.com/agentty-xyz/agentty/blob/main/CONTRIBUTING.md)
   and the root
   [`AGENTS.md`](https://github.com/agentty-xyz/agentty/blob/main/AGENTS.md), then the
   `AGENTS.md` nearest to the files you change.
1. Set up the checkout with the
   [development setup](https://github.com/agentty-xyz/agentty/blob/main/skills/setup-development/SKILL.md).
1. Find the package that owns the change in [Packages](@/docs/project/packages.md).
1. Keep the change to one concern and add its tests, with outside systems behind the
   [Testability Boundaries](@/docs/project/testability-boundaries.md).
1. Run the checks the
   [validation workflow](https://github.com/agentty-xyz/agentty/blob/main/skills/validate-changes/SKILL.md)
   names, review your branch, and open the pull request.

A failing check names its fix; [Rule Enforcement](@/docs/project/rule-enforcement.md)
explains the checks and their exceptions. To change these pages, read
[Managing Docs with Zola](@/docs/project/managing-docs-with-zola.md).
