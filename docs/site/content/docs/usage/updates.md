+++
title = "Updates"
description = "How Agentty updates itself, agentty self update, and restarting into a new version."
weight = 9
+++

<a id="usage-auto-update"></a> Agentty checks the npm registry at startup and hourly.
When a newer version exists, it updates through the installer that owns the running
binary. Agentty finds that installer from where the binary lives and what the installer
itself reports or records, never from the path name alone:

| Installation                 | Update                                                          | Recognized when                                                                                                     |
| ---------------------------- | --------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| Global `npm`, Bun, or `pnpm` | The same package manager installs `agentty@latest`.             | Exactly one manager's global installation is the running binary.                                                    |
| Shell installer              | The latest installer reruns for the recorded install directory. | Its receipt names the running binary, with this version or a newer one.                                             |
| `cargo install`              | `cargo install agentty --locked` into the same root.            | Cargo's install record in the root holding the binary lists Agentty from crates.io, at this version or a newer one. |
| `cargo-binstall`             | `cargo-binstall` installs the latest release.                   | As for Cargo, and `cargo-binstall` lists Agentty too.                                                               |
| Homebrew                     | `brew upgrade agentty-xyz/tap/agentty`.                         | The binary is in the cellar `brew` reports for that formula.                                                        |
| `npx`                        | Nothing: `npx agentty` fetches the latest release on each run.  | The binary is in the `_npx` directory of the `npm` cache.                                                           |

<!-- more -->

Updates never change `PATH`. The status bar shows progress and asks you to
[restart](#usage-restart-into-update); a `cargo install` update compiles Agentty and can
take a while. Any other binary, such as a local build or a Cargo install from a path, a
Git repository, or another registry, updates manually, as does an update that fails:
rerun your original installation command. Shell installs of `v0.19.5` or earlier used an
older installer: rerun the shell installer once to enable automatic updates. See
[Installation](@/docs/getting-started/installation.md) for update commands.

A failed automatic update is retried after an hour, then after twice as long for each
further failure in a row, up to one day, so a build that keeps failing does not rerun
every hour. A newer release or a successful update ends the wait, and restarting Agentty
tries again at startup. [`agentty self update`](#usage-self-update) always tries at
once.

```bash
agentty --no-update
```

This disables automatic installation but keeps update checks and hints. See
[Backend Selection](@/docs/agents/backends.md#selecting-a-backend) for agent CLI
refresh. Use `agentty --help` for launch options and `agentty --version` for the
installed version.

## Update on Demand

<a id="usage-self-update"></a> `agentty self update` updates without opening the
terminal UI, for scripts and for runs started with `--no-update`. It looks up the latest
release and says so when this one is already the latest. Otherwise it updates through
the same installer as the table above and prints the old and new versions, then asks you
to restart Agentty:

```bash
agentty self update
```

| Code | Meaning                                                                                    |
| ---- | ------------------------------------------------------------------------------------------ |
| `0`  | Agentty was updated, is already the latest, or runs through `npx`, which needs no install. |
| `1`  | The latest release could not be looked up.                                                 |
| `2`  | The arguments are invalid.                                                                 |
| `3`  | This installation cannot be updated in place: rerun your original installation command.    |
| `4`  | The installer failed or did not finish; the end of its error output is printed.            |

## Restart Into the Update

<a id="usage-restart-into-update"></a> Once a newer version is installed, by the
automatic update or by another command such as `agentty self update`, which Agentty
notices at its next hourly check, press `R` in any list tab to restart into it after
confirmation; `?` lists the key while it is available. Agentty offers it only when the
binary it would start reports the new version: when an installer leaves that path on the
old version, as a `pnpm` or Bun global install can, the status bar still asks you to
restart, and you start Agentty again yourself. Once confirmed, Agentty takes no new
work, stops background work the way quitting does, closes the database, restores the
terminal, and starts the same command again in the same terminal, with the same
arguments. The active project and tab reopen, and sessions keep their state, including
unsent composer drafts and queued messages.

While any session runs a turn or another operation, such as a sync, rebase, merge, or
focused review, while background agent work runs, such as title or commit-message
generation or a graph reply, while a project syncs, or while an update installs, `R`
lists that work and offers **Restart When Idle** instead. Once you confirm, running work
continues, but nothing new starts:

- A follow-up to a session that runs a turn joins its queue as usual, and a reply to a
  session in `Review` joins its queue instead of starting a turn; both get a `[Restart]`
  notice.
- A new session's first prompt and a reply to a session in any other status, such as one
  waiting on a question, are refused and stay in the composer to send later. Leaving a
  refused new session's composer, even with `Esc`, keeps the session and its draft.
- Queued prompts, graph nodes not yet started, even in a running graph, automatic
  orchestrator turns, and automatic focused reviews wait.

Queued prompts and the prompts kept in a composer carry over to the new version: queued
prompts come back held until your next message to their session, as described in
[Active Turns and the Message Queue](@/docs/usage/workflow.md#active-turns-and-the-message-queue),
and a kept prompt reopens as the session's draft. The status bar shows what the restart
still waits for. When the last work ends, Agentty checks again that the installed binary
reports the new version and restarts as above; if it does not, it cancels the restart
and says why. Sessions waiting for your answer do not hold it up. Press `R` again in a
list tab to cancel the waiting restart; work that waited then starts. Automatic reviews
that waited start after the restart too. An `npx` run cannot restart in place: quit and
run the `npx` command again. When the restart cannot start the new binary, Agentty exits
with the reason, and starting it again runs the installed version.
