+++
title = "Why We Ended the Agentty Terminal App"
description = "Agentty ADE, the agentty terminal app, has ended with v0.26.0. Why we stopped, what its usage looked like, and which agent tools we work on now."
date = 2026-12-31
authors = [ "Vladimir Minev"]
[extra]
author_url = "https://github.com/minev-dev"
+++

<a id="blog-terminal-app-intro"></a> We have ended development of Agentty ADE, the
`agentty` terminal app that ran coding agents in sessions. We think most coding agent
harnesses can now do by themselves what we built it for. Building it gave us experience,
and we now focus on our other agent tools. v0.26.0, released on December 31, 2026, is
the last version and gets no more fixes.

<!-- more -->

## Harnesses Caught Up

The app gave each agent session its own Git worktree and showed you the output and the
diff before you merged. When harnesses do this work themselves, a separate app around
them adds little.

Dynamic graph execution is an example. Our `/graph` command planned a task as a graph of
agent steps for you to approve, ran independent read-only steps at the same time, and
let the session's model add steps as the work went on. It shipped in the app, but we
think Claude Code's
[ultracode mode](https://code.claude.com/docs/en/workflows#let-claude-decide-with-ultracode),
in which Claude plans a workflow of subagents for each substantive task, already does
this better.

## Usage in the Last Month

On the busiest day we recorded launches from five installations. After December 4 we
recorded none.

<figure class="usage-chart">
  <div class="usage-chart-plots">
    <div role="img" aria-label="Bar chart of unique users per day: 2 on November 30, 5 on December 2, 3 on December 4, and 0 on every other day through December 30, 2026.">
      <p class="usage-chart-title">Unique users per day</p>
      <div class="usage-chart-bars">
        <span style="--day: 1; --count: 2">2</span>
        <span style="--day: 3; --count: 5">5</span>
        <span style="--day: 5; --count: 3">3</span>
      </div>
      <div class="usage-chart-axis"><span>Nov 30</span><span>Dec 15</span><span>Dec 30</span></div>
    </div>
    <div role="img" aria-label="Bar chart of launches per day: 4 on November 30, 5 on December 2, 3 on December 4, and 0 on every other day through December 30, 2026.">
      <p class="usage-chart-title">Launches per day</p>
      <div class="usage-chart-bars">
        <span style="--day: 1; --count: 4">4</span>
        <span style="--day: 3; --count: 5">5</span>
        <span style="--day: 5; --count: 3">3</span>
      </div>
      <div class="usage-chart-axis"><span>Nov 30</span><span>Dec 15</span><span>Dec 30</span></div>
    </div>
  </div>
  <figcaption>November 30 to December 30, 2026. The bars are November 30, December 2, and December 4; every other day is 0. Source: launch events that release builds sent to our PostHog project. Each installation counts as one user. Launches with <code>--disable-telemetry</code> are not counted.</figcaption>
</figure>

## What We Work On Now

The app also gave us experience with two of the tools below: our harness was one of its
agents, and Testty tested its interface.

- [Harness and Router](@/docs/harness/_index.md): run an agent, or call models from
  Rust.
- [Sync](@/docs/sync/_index.md): a shared record of the work that agents do in a
  project.
- [Vision](@/docs/vision/_index.md): pull request reviews by a model you choose.
- [Testty](@/docs/testty/_index.md): end-to-end tests for terminal apps.
- [Usage](@/docs/ag-usage/_index.md): token and time reports for Claude Code runs.
- [Release](@/docs/ag-release/_index.md): GitHub releases for Cargo workspaces.

## If You Use the App

Thank you. You can keep using v0.26.0, and `npm install -g agentty` still installs it,
but plan a move to a maintained harness. If you have an earlier version, read the
[release notes](https://github.com/agentty-xyz/agentty/releases/tag/v0.26.0) now: the
app updates itself unless you start it with `--no-update`, and the update deletes some
stored data and cannot be undone.

## What Comes Next

The app has ended, but our work has not. We are actively building new developer tools
for the agentic future, where agents do more of the work and developers need good ways
to guide, check, and trust it. The tools above are open source, and there is more to
come: follow along or join in [on GitHub](https://github.com/agentty-xyz/agentty).

The Agentty app might also come back one day, in one or more different forms.
