# Agentty Usage (`ag-usage`)

`ag-usage` reports what [Claude Code](https://code.claude.com/docs/) runs used on their
[Sync](https://agentty.xyz/docs/sync/) tasks: tokens and working time. It reads the
records Claude Code keeps on your machine, finds the task each run worked on, and sends
the totals with Sync's
[`report_usage` tool](https://agentty.xyz/docs/sync/mcp/#sync-mcp-usage).

It is optional, and Sync does not depend on it. It reads Claude Code only; for any other
agent, a script can call the same tool.

## Run it

It has no release yet, so install it from a checkout of this repository:

```sh
cargo install --locked --path apps/ag-usage
```

Look at what it would report first. A dry run needs no server and no token, and sends
nothing:

```sh
ag-usage --dry-run --project acme
```

Then report, with your member's
[token](https://agentty.xyz/docs/sync/administration/#sync-admin-tokens) in
`AGENTTY_SYNC_TOKEN`:

```sh
ag-usage --project acme --server http://127.0.0.1:8788/mcp/acme
```

The token can do all of the project's work, so keep it out of files and command lines:
let your shell read it from a password manager. It has no flag for that reason. The
server's address must be an `https` URL, or an `http` one with a loopback host, so that
the token never crosses a network in clear text.

| Setting     | Variable               | Default                                              | Meaning                              |
| ----------- | ---------------------- | ---------------------------------------------------- | ------------------------------------ |
| `--project` | `AGENTTY_SYNC_PROJECT` | Required                                             | The key of the Sync project          |
| `--server`  | `AGENTTY_SYNC_URL`     | Required, except on a dry run                        | The address of Sync's MCP endpoint   |
|             | `AGENTTY_SYNC_TOKEN`   | Required, except on a dry run                        | Your member's token                  |
| `--days`    |                        | `7`                                                  | Report runs active in this many days |
| `--records` |                        | `projects` in `$CLAUDE_CONFIG_DIR` or in `~/.claude` | The folder to look for records in    |
| `--dry-run` |                        | Off                                                  | Print the result and send nothing    |

Run it as often as you like, also while runs are working. It keeps no state: each time
it counts from the start, and a report replaces the earlier one of the same run.

It exits with `1` when Sync refused a report, when Sync did not answer, and when it
could not count a recent run. The next catch-up sends every report again.

## Which task a run belongs to

A run is one session, or one helper that a session started. Each is counted on its own.

1. The tasks of its claim-bearing calls count first: the Sync calls that hand over a
   `claim_id`, take a claim, or create a task with one. Reading a task with `get_task`
   never counts.

1. A run without such a call belongs to the task that its brief, the first text it was
   given, names on a line of its own:

   ```text
   Sync task: #12
   ```

   Add that line to the brief of a helper that works on a task without its claim, such
   as a reviewer.

A run that names two or more tasks, such as a session that coordinates helpers, is never
reported and never split. The output lists it, with the totals of all runs it left out.
When such a run was reported on its first task before it named another, that report is
withdrawn. So is a report made while a call that takes a claim had no answer yet, once
Sync refused it.

A call that does not say its project counts as one of `--project`. If your runs work on
several Sync projects without naming them, give `--records` the folder of one checkout's
records at a time.

## What it counts

| Figure                | From the records                                                                                                             |
| --------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| `input_tokens`        | Plain input, input written to the cache, and input read from it                                                              |
| `cached_input_tokens` | Input read from the cache                                                                                                    |
| `output_tokens`       | All output, reasoning included                                                                                               |
| `active_seconds`      | The time spent on responses and tool calls, overlaps counted once. Waiting for a person's next message or answer is left out |

- Claude Code writes several records for one response. Each response counts once, by its
  ID, also when a copied run repeats it. It counts for the run whose file was created
  first. When a run in the reported days shares responses with an older one, the older
  one is reported again too, and a report whose responses all count for another run is
  withdrawn.
- A response that follows the end of a turn without new input counts its tokens, but not
  the time before it, since the records do not say when that work began.
- Processor time and memory stay unreported: the records do not hold them.
- Time in tools includes waiting, such as for CI, and a permission prompt that waits for
  you.

A report holds these figures, the task's number, the model, the time of the run's last
record, the labels `session` or `helper`, and `ag-usage` as the program that counted.
Its source is a hash of the run's ID and the model. No path, host name, text,
`claim_id`, or session ID leaves the machine.

## How far back it reaches

It can recover what Claude Code still keeps. Claude Code deletes a run's records once
they are older than its
[`cleanupPeriodDays`](https://code.claude.com/docs/en/settings-reference#cleanupperioddays),
30 days by default. To catch up after a longer break, raise `--days`; to reach further
back later, raise that setting before the records are deleted.

A copied run can outlive its original. Once the original's records are deleted, or can
no longer be read, the copy counts the responses they shared, and the original's earlier
report stays in Sync. Those responses then count twice.

The format of the records belongs to Claude Code and can change in any release. When a
run holds a record of an unknown shape, `ag-usage` does not report the run and prints
the file's name, the line, and what is unknown, so a change is seen rather than counted
wrong. One change can pass unseen: a new type of record that counts tokens anywhere but
in a `usage` with `input_tokens` or `output_tokens`.
