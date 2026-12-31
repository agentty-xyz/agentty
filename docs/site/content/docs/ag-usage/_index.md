+++
title = "Agentty Usage"
description = "ag-usage reports the tokens and working time that Claude Code runs used to their Sync tasks. Install it from source and preview a report with a dry run."
weight = 7
sort_by = "weight"
template = "docs-page.html"
[extra]
overview = true
+++

<a id="ag-usage-overview"></a> `ag-usage` reports what
[Claude Code](https://code.claude.com/docs/) runs used on their
[Sync](@/docs/sync/_index.md) tasks. It reads the records Claude Code keeps on your
machine, finds the task each run worked on, and sends the totals to Sync. It is
optional, and it reads no other agent's records.

<!-- more -->

## What It Measures

<a id="ag-usage-measures"></a>

- **Tokens:** input, input read from the cache, and output, with each model response
  counted once.
- **Working time:** the time spent on responses and tool calls, without the wait for a
  person's next message.

A run belongs to the task it claimed, or to the task its brief names on a line such as
`Sync task: #12`. A run that names several tasks is listed but not reported. A report
carries these figures, the task's number, the model, and the time of the run's last
record: no path, message text, or session ID leaves the machine.

## Install

<a id="ag-usage-install"></a> `ag-usage` has no release, so build it from a checkout
with a [Rust toolchain](https://rustup.rs):

```bash
git clone https://github.com/agentty-xyz/agentty.git
cd agentty
cargo install --locked --path apps/ag-usage
```

## Report Your Runs

<a id="ag-usage-example"></a> Look at the report first. A dry run needs no server and no
token, and sends nothing. `acme` stands for the key of your Sync project:

```bash
ag-usage --dry-run --project acme
```

Then send it to your server, with your member's
[token](@/docs/sync/administration.md#sync-admin-tokens) in the `AGENTTY_SYNC_TOKEN`
environment variable:

```bash
ag-usage --project acme --server http://127.0.0.1:8788/mcp/acme
```

It covers runs active in the last 7 days; `--days` changes that. Repeat it as often as
you like: a new report replaces the earlier one of the same run.

## Read More

The
[package document](https://github.com/agentty-xyz/agentty/blob/main/apps/ag-usage/README.md)
lists every setting, how a run is matched to its task, and how far back the records
reach.
