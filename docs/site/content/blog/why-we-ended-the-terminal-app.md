+++
title = "Why We Ended the Agentty Terminal App"
description = "Agentty ADE, the agentty terminal app, has ended with v0.26.0. Why we stopped, what its usage looked like, and which agent tools we work on now."
date = 2026-12-31
+++

<a id="blog-terminal-app-intro"></a> We have ended development of Agentty ADE, the
`agentty` terminal app that ran coding agents in sessions. v0.26.0, released on December
31, 2026, is its last version and gets no more fixes.

<!-- more -->

## Harnesses Caught Up

The app gave each agent session its own Git worktree and showed you the output and the
diff before you merged. We think most coding agent harnesses can now do by themselves
what we built it for, so a separate app around them adds little.

Our `/graph` command is an example. It turned a task into a graph of agent steps that
you approved. Independent read-only steps ran at the same time, and the session's model
could add steps while the work went on. It shipped, and it is still in v0.26.0. But we
think Claude Code's
[ultracode mode](https://code.claude.com/docs/en/workflows#let-claude-decide-with-ultracode),
in which Claude plans a workflow of subagents for each substantive task, already does
this better.

## Usage Was Low

In the app's last month, the most installations we saw on one day was five. After
December 4 we saw none.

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
  <figcaption>November 30 to December 30, 2026. The bars are November 30, December 2, and December 4; every other day is 0. Source: the launch events that release builds sent to our PostHog project, with each installation as one user. Launches with <code>--disable-telemetry</code> sent none.</figcaption>
</figure>

## What We Work On Now

Building the app gave us experience with running coding agents. It used our harness as
one of its agents, and we tested its interface with Testty. We now focus on these and
our other agent tools:

- [Harness and Router](@/docs/harness/_index.md): run an agent, or call models from
  Rust.
- [Sync](@/docs/sync/_index.md): a shared record of the work that agents do in a
  project.
- [Vision](@/docs/vision/_index.md): pull request reviews by a model you choose.
- [Testty](@/docs/testty/_index.md): end-to-end tests for terminal apps.
- [Usage](@/docs/ag-usage/_index.md) and [Release](@/docs/ag-release/_index.md): token
  reports for agent runs, and GitHub releases for Cargo workspaces.

## If You Use the App

v0.26.0 keeps working, and `npm install -g agentty` still installs it, but plan a move
to a maintained harness. Read the
[release notes](https://github.com/agentty-xyz/agentty/releases/tag/v0.26.0) before you
update, because you cannot go back to an earlier version afterwards.
